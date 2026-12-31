//! Match selection for PLZ blocks.
use super::{
    ALIGN_LOG, ALIGNED, DELTA, LITERAL_LOG, RECENT, SEQUENCE_LOG, Table, distance_code, encoder,
    remember,
};

use std::cell::Cell;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Sequence {
    pub literals: u32,
    pub matched: u32,
    pub distance: u32,
}

impl Sequence {
    pub(super) fn literals(len: usize) -> Self {
        Self {
            literals: len as u32,
            matched: 0,
            distance: 1,
        }
    }

    // A final literal-only sequence also stores a zero match symbol.
    pub fn match_value(&self) -> usize {
        self.matched.saturating_sub(2) as usize
    }
}

const NONE: u32 = u32::MAX;
const NICE_LEN: usize = 128;
const SHORT_DISTANCE: usize = 1024;

#[derive(Clone, Copy)]
struct Search {
    literal_bits: i32,
    lookahead_cost: i32,
}

pub(super) fn wide_alphabet(bytes: &[u8]) -> bool {
    // Large alphabets make distant, longer matches worth more extra bits.
    let mut seen = [false; 256];
    for &b in bytes.iter().take(4096) {
        seen[b as usize] = true;
    }
    seen.iter().filter(|&&present| present).count() > 128
}

fn search_for(bytes: &[u8]) -> Search {
    let wide = wide_alphabet(bytes);
    Search {
        literal_bits: if wide { 8 } else { 6 },
        lookahead_cost: if wide { 4 } else { 5 },
    }
}

#[derive(Clone, Copy, Default)]
struct Match {
    len: usize,
    distance: usize,
    score: i32,
}

// Both slices belong to the same block. Matches can overlap their source.
fn common(bytes: &[u8], a: usize, b: usize) -> usize {
    let mut n = 0;
    while a + n + 8 <= bytes.len() {
        let word = |i| u64::from_le_bytes(bytes[i..i + 8].try_into().unwrap());
        let diff = word(a + n) ^ word(b + n);
        if diff != 0 {
            return n + (diff.trailing_zeros() / 8) as usize;
        }
        n += 8;
    }
    while a + n < bytes.len() && bytes[a + n] == bytes[b + n] {
        n += 1;
    }
    n
}

// No nested parallel work runs while a finder is active. Taking ownership
// also lets a reentrant call start with fresh scratch instead of aliasing.
thread_local! {
    static INDEX: Cell<Index> = Cell::default();
}

#[derive(Default)]
pub(super) struct Index {
    bits: u32,
    heads: Vec<u32>,
    triples: Vec<u32>,
    pair_head: Vec<u32>,
    prev: Vec<u32>,
    short: Vec<u32>,
    pairs: Vec<u32>,
}

fn reset<T: Clone>(v: &mut Vec<T>, n: usize, value: T) {
    v.clear();
    v.resize(n, value);
}

impl Index {
    fn width(len: usize) -> u32 {
        len.next_power_of_two().ilog2().min(17)
    }

    fn init(&mut self, bits: u32) {
        self.bits = bits;
        reset(&mut self.heads, 1 << bits, NONE);
        reset(&mut self.triples, 1 << bits.min(15), NONE);
        reset(&mut self.pair_head, 65536, NONE);
        self.prev.clear();
        self.short.clear();
        self.pairs.clear();
    }

    fn extend(&mut self, bytes: &[u8]) {
        let bits = self.bits;
        self.pairs.reserve(bytes.len());
        for (i, b) in bytes.windows(2).enumerate() {
            let key = u16::from_le_bytes([b[0], b[1]]) as usize;
            self.pairs
                .push(std::mem::replace(&mut self.pair_head[key], i as u32));
        }
        self.prev.reserve(bytes.len());
        self.short.reserve(bytes.len());
        for (i, word) in bytes.windows(4).enumerate() {
            let value = u32::from_le_bytes(word.try_into().unwrap());
            let four = hash(value, bits);
            let three = hash(value & 0xff_ffff, bits.min(15));
            self.prev
                .push(std::mem::replace(&mut self.heads[four], i as u32));
            self.short
                .push(std::mem::replace(&mut self.triples[three], i as u32));
        }
    }
}

fn hash(x: u32, width: u32) -> usize {
    (x.wrapping_mul(0x9e37_79b1) >> (32 - width)) as usize
}

pub(super) struct Finder<'a> {
    bytes: &'a [u8],
    index: Index,
    depth: usize,
}

impl Drop for Finder<'_> {
    fn drop(&mut self) {
        INDEX.set(std::mem::take(&mut self.index));
    }
}

impl<'a> Finder<'a> {
    pub(super) fn new(bytes: &'a [u8]) -> Self {
        let _timer = encoder::FINDER.time();
        let mut index = INDEX.take();
        let bits = Index::width(bytes.len());
        index.init(bits);
        index.extend(bytes);
        // A three-byte match may end exactly at the block boundary.
        let tail = &bytes[bytes.len() - 3..];
        let value = u32::from_le_bytes([tail[0], tail[1], tail[2], 0]);
        index.short.push(index.triples[hash(value, bits.min(15))]);
        index.prev.push(NONE);
        Self {
            bytes,
            index,
            depth: if bytes.len() <= 64 * 1024 { 128 } else { 64 },
        }
    }

    // Check one position in eight against the full index. A block with
    // fewer than one repeated four-byte prefix per KiB of sampled input
    // is unlikely to pay for a match search.
    pub(super) fn sparse(&self) -> bool {
        let threshold = self.bytes.len() / 8192;
        if threshold == 0 {
            return false;
        }
        let mut hits = 0;
        for i in (0..self.index.prev.len() - 1).step_by(8) {
            let j = self.index.prev[i] as usize;
            if j < i && self.bytes[i..i + 4] == self.bytes[j..j + 4] {
                hits += 1;
                if hits >= threshold {
                    return false;
                }
            }
        }
        true
    }

    // Recent offsets come first. The hash chains then visit matching
    // prefixes from nearest to farthest. Only longer matches can improve
    // on a prefix already found at a lower distance cost.
    fn matches(
        &self,
        pos: usize,
        recent: &[usize],
        depth: usize,
        mut offer: impl FnMut(usize, usize, i32),
    ) {
        if pos >= self.index.pairs.len() {
            return;
        }
        let mut longest = 0;
        let mut consider = |at: usize, cost: i32, longest: &mut usize| {
            if self.bytes[pos + *longest] != self.bytes[at + *longest] {
                return false;
            }
            let len = common(self.bytes, pos, at);
            if len > *longest
                && (len >= 3 || (len == 2 && (cost <= 4 || pos - at <= SHORT_DISTANCE)))
            {
                offer(len, pos - at, cost);
                *longest = len;
            }
            len >= NICE_LEN || pos + len == self.bytes.len()
        };
        for (i, &distance) in recent.iter().enumerate() {
            if pos >= distance && consider(pos - distance, 1 + i as i32, &mut longest) {
                return;
            }
        }
        let pair = self.index.pairs[pos];
        if pair != NONE && pos - pair as usize <= SHORT_DISTANCE && longest < 2 {
            let distance = pos - pair as usize;
            if consider(pair as usize, distance.ilog2() as i32 + 4, &mut longest) {
                return;
            }
        }
        if pos >= self.index.prev.len() || pos + longest == self.bytes.len() {
            return;
        }
        let short = self.index.short[pos];
        if short != NONE
            && consider(
                short as usize,
                (pos - short as usize).ilog2() as i32 + 4,
                &mut longest,
            )
        {
            return;
        }
        let mut at = self.index.prev[pos];
        let mut last = pos;
        for _ in 0..depth {
            if at == NONE {
                return;
            }
            last = at as usize;
            if at != short && consider(last, (pos - last).ilog2() as i32 + 4, &mut longest) {
                return;
            }
            at = self.index.prev[last];
        }

        // A longer match must also agree on the four bytes ending just
        // beyond the best prefix. Switch to that chain when the initial
        // prefix has too many hits. Keep distances in increasing order.
        if at == NONE || longest < 4 {
            return;
        }
        let shift = longest - 3;
        at = self.index.prev[pos + shift];
        for _ in 0..self.depth {
            if at == NONE || (at as usize) < shift {
                break;
            }
            let candidate = at as usize - shift;
            if candidate < last
                && consider(
                    candidate,
                    (pos - candidate).ilog2() as i32 + 4,
                    &mut longest,
                )
            {
                break;
            }
            at = self.index.prev[at as usize];
        }
    }

    fn best(&self, pos: usize, recent: [usize; 4], search: Search) -> Match {
        let mut best = Match::default();
        self.matches(pos, &recent, 32, |len, distance, cost| {
            let score = (len as i32 - 1) * search.literal_bits - cost;
            if score > best.score {
                best = Match {
                    len,
                    distance,
                    score,
                };
            }
        });
        best
    }

    pub(super) fn parse(&self) -> Vec<Sequence> {
        let _timer = encoder::INITIAL_PARSE.time();
        let search = search_for(self.bytes);
        let mut parsed = Vec::new();
        let mut recent = RECENT;
        let mut pos = 0;
        let mut anchor = pos;
        let mut saved = None;
        while pos < self.bytes.len() {
            let hit = saved
                .take()
                .unwrap_or_else(|| self.best(pos, recent, search));
            if hit.len == 0 {
                pos += 1;
                continue;
            }
            if hit.len < NICE_LEN {
                let next = self.best(pos + 1, recent, search);
                if next.score > hit.score + search.lookahead_cost {
                    saved = Some(next);
                    pos += 1;
                    continue;
                }
            }
            parsed.push(Sequence {
                literals: (pos - anchor) as u32,
                matched: hit.len as u32,
                distance: hit.distance as u32,
            });
            remember(&mut recent, hit.distance);
            pos += hit.len;
            anchor = pos;
        }
        if anchor < pos {
            parsed.push(Sequence {
                literals: (pos - anchor) as u32,
                matched: 0,
                distance: recent[0] as u32,
            });
        }
        parsed
    }
}

// Entropy in 1/64 bits, using the frequencies that will actually be
// serialized. The integer logarithm is reproducible on all build hosts.
const BIT: u32 = 64;

fn prices(table: &Table, log: u32) -> [u32; 256] {
    table.map(|(_, n)| {
        if n == 0 {
            return BIT * (log + 1);
        }
        let mut cost = BIT * (log - n.ilog2());
        let mut x = u64::from(n) << (30 - n.ilog2());
        for shift in (0..6).rev() {
            x = (x * x) >> 30;
            if x >= 1 << 31 {
                x >>= 1;
                cost -= 1 << shift;
            }
        }
        cost
    })
}

pub(super) struct Prices {
    ll: [u32; 256],
    ml: [u32; 256],
    distance: [[u32; 256]; 4],
    align: [u32; 256],
    literal: Vec<[u32; 256]>,
    mode: u8,
}

impl Prices {
    pub(super) fn new(tables: &[Table], bytes: &[Table], mode: u8) -> Self {
        // Values 16..63 have both direct and extended encodings. Price
        // them once per model, outside the match-prefix loop.
        let mut ml = prices(&tables[1], SEQUENCE_LOG);
        for v in 16usize..64 {
            let w = v.ilog2();
            ml[v] = ml[v].min(ml[60 + w as usize] + BIT * w);
        }
        Self {
            ll: prices(&tables[0], SEQUENCE_LOG),
            ml,
            distance: std::array::from_fn(|i| prices(&tables[2 + i], SEQUENCE_LOG)),
            align: prices(&tables[6], ALIGN_LOG),
            literal: bytes.iter().map(|t| prices(t, LITERAL_LOG)).collect(),
            mode,
        }
    }

    // Each sequence has exactly one literal-length symbol. Charging it
    // an extra 2.5 bits favours longer copies and fewer decoder iterations.
    pub(super) fn prefer_fewer_sequences(&mut self) {
        for cost in &mut self.ll {
            *cost += 5 * BIT / 2;
        }
    }

    fn literal_length(&self, len: usize) -> u32 {
        if len < 16 {
            self.ll[len]
        } else {
            let w = len.ilog2();
            self.ll[12 + w as usize] + BIT * w
        }
    }

    fn match_length(&self, len: usize) -> u32 {
        let v = len - 2;
        if v < 64 {
            return self.ml[v];
        }
        let w = v.ilog2();
        self.ml[60 + w as usize] + BIT * w
    }
}

// One path ending in a match per byte boundary, plus an open literal run.
// Only the next NICE_LEN boundaries need full predictor state. Longer
// matches jump directly to their endpoint and discard all shorter paths.
#[derive(Clone, Copy)]
struct Step {
    cost: u32,
    start: u32,
    matched: u32,
    recent: [u32; 4],
    context: u32,
}

impl Step {
    const EMPTY: Self = Self {
        cost: u32::MAX,
        start: 0,
        matched: 0,
        recent: [0; 4],
        context: 0,
    };

    fn root() -> Self {
        Self {
            cost: 0,
            recent: RECENT.map(|d| d as u32),
            ..Self::EMPTY
        }
    }

    fn literal(mut self, bytes: &[u8], i: usize, prices: &Prices) -> Self {
        let mut b = bytes[i];
        let row = match prices.mode {
            super::POSITION => {
                let lane = self.context & 3;
                self.context += 1;
                lane
            }
            super::PREVIOUS => {
                let prev = self.context >> 30;
                self.context = (self.context << 8) | u32::from(b);
                prev
            }
            _ => {
                let d = self.recent[0] as usize;
                if prices.mode == DELTA && d <= i {
                    b = b.wrapping_sub(bytes[i - d]);
                }
                0
            }
        };
        self.cost += prices.literal[row as usize][b as usize];
        self
    }

    // Close the literal run with each attainable match and relax the
    // cost at its endpoint. A jump takes the longest offered match,
    // breaking ties on cost just like a regular endpoint.
    fn relax(
        self,
        bytes: &[u8],
        i: usize,
        prices: &Prices,
        matches: &[(u32, u32)],
        steps: &mut [Step; NICE_LEN],
        jump: &mut Step,
    ) {
        let recent = self.recent.map(|d| d as usize);
        let ll = i - self.start as usize;
        let prefix = self.cost + prices.literal_length(ll);
        let mut longest = 1;
        let mut offer = |len: usize, d: usize| {
            if len <= longest {
                return;
            }
            let (code, width) = distance_code(recent, d);
            let base = prefix
                + BIT * width
                + if code >= ALIGNED {
                    prices.align[d & 15]
                } else {
                    0
                };
            let mut next = recent;
            remember(&mut next, d);
            let first = (longest + 1).max(if d <= SHORT_DISTANCE || code < 4 {
                2
            } else {
                3
            });
            longest = len;
            let row = usize::from(ll == 0);
            let short = base + prices.distance[2 + row][code];
            let normal = base + prices.distance[row][code];
            let path = Step {
                recent: next.map(|d| d as u32),
                ..self
            };
            if len >= NICE_LEN {
                let cost = normal + prices.match_length(len);
                if len > jump.matched as usize || (len == jump.matched as usize && cost < jump.cost)
                {
                    *jump = Step {
                        cost,
                        matched: len as u32,
                        ..path
                    };
                }
                return;
            }
            // Test short prefixes individually. Beyond the direct
            // length alphabet offer only the full match.
            let mut update = |l: usize, cost| {
                let step = &mut steps[(i + l) % NICE_LEN];
                if cost < step.cost {
                    *step = Step {
                        cost,
                        matched: l as u32,
                        ..path
                    };
                }
            };
            for l in first..=len.min(64) {
                let cost = if l < 4 { short } else { normal };
                update(l, cost + prices.ml[l - 2]);
            }
            if len > 64 {
                update(len, normal + prices.match_length(len));
            }
        };
        for d in recent {
            if d <= i && bytes[i] == bytes[i - d] {
                let len = common(bytes, i, i - d);
                offer(len, d);
                if len >= NICE_LEN {
                    break;
                }
            }
        }
        for &(len, d) in matches {
            offer(len as usize, d as usize);
        }
    }
}

// A block owns this search cache across all its pricing passes.
pub(super) struct Forward<'a> {
    finder: &'a Finder<'a>,
    trace: Vec<Sequence>,
    cache: MatchCache,
}

// Cache increasing-length chain results, independent of recent offsets.
// Limit the retained list to four pairs per input byte on average.
struct MatchCache {
    spans: Vec<(u32, u32)>,
    pairs: Vec<(u32, u32)>,
    used: usize,
}

impl MatchCache {
    fn matches(&mut self, finder: &Finder<'_>, i: usize) -> &[(u32, u32)] {
        let (start, end) = self.spans[i];
        if start != NONE {
            return &self.pairs[start as usize..end as usize];
        }
        self.pairs.truncate(self.used);
        let start = self.used;
        finder.matches(i, &[], finder.depth, |len, d, _| {
            self.pairs.push((len as u32, d as u32));
        });
        if self.pairs.len() <= self.spans.len() * 4 {
            self.used = self.pairs.len();
            self.spans[i] = (start as u32, self.used as u32);
        }
        &self.pairs[start..]
    }
}

impl<'a> Forward<'a> {
    pub(super) fn new(finder: &'a Finder<'a>) -> Self {
        let n = finder.bytes.len();
        Self {
            finder,
            trace: vec![Sequence::literals(0); n + 1],
            cache: MatchCache {
                spans: vec![(NONE, 0); n],
                pairs: Vec::with_capacity(n),
                used: 0,
            },
        }
    }

    pub(super) fn reparse(&mut self, prices: &Prices) -> Vec<Sequence> {
        let _timer = encoder::REPARSE.time();
        let bytes = self.finder.bytes;
        let n = bytes.len();
        let mut steps = [Step::EMPTY; NICE_LEN];
        let mut open = Step::root();
        let mut best = open;
        let mut i = 0;
        loop {
            // Once a boundary is reached, only its incoming sequence is
            // needed to trace the path backwards at the end of the pass.
            if best.cost != u32::MAX {
                self.trace[i] = Sequence {
                    literals: i as u32 - best.start - best.matched,
                    matched: best.matched,
                    distance: best.recent[0],
                };
            }
            if i == n {
                break;
            }
            let fresh = Step {
                start: i as u32,
                ..best
            };
            let alternatives = fresh.cost != u32::MAX && open.start != fresh.start;
            let matches = self.cache.matches(self.finder, i);
            let mut jump = Step::EMPTY;
            open.relax(bytes, i, prices, matches, &mut steps, &mut jump);
            if alternatives {
                fresh.relax(bytes, i, prices, matches, &mut steps, &mut jump);
            }
            if jump.matched != 0 {
                i += jump.matched as usize;
                steps.fill(Step::EMPTY);
                best = jump;
                open = Step {
                    start: i as u32,
                    ..jump
                };
                continue;
            }
            open = open.literal(bytes, i, prices);
            if alternatives {
                let new = fresh.literal(bytes, i, prices);
                if new.cost + prices.ll[1]
                    < open.cost + prices.literal_length(i + 1 - open.start as usize)
                {
                    open = new;
                }
            }
            i += 1;
            best = std::mem::replace(&mut steps[i % NICE_LEN], Step::EMPTY);
        }
        let mut result = Vec::new();
        let tail = n - open.start as usize;
        if tail != 0
            && open.cost + prices.literal_length(tail) + prices.ml[0] + prices.distance[2][0]
                < best.cost
        {
            result.push(Sequence {
                literals: tail as u32,
                matched: 0,
                distance: open.recent[0],
            });
            i -= tail;
        }
        while i != 0 {
            let seq = self.trace[i];
            debug_assert!(seq.matched >= 2);
            result.push(seq);
            i -= (seq.literals + seq.matched) as usize;
        }
        result.reverse();
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reused_scratch_matches_a_fresh_index() {
        let bytes: Vec<_> = (0..16384).map(|i| (i * 17 + i / 23) as u8).collect();
        for size in [4096, 10000, 32, 3973, 4096] {
            let input = &bytes[..size];
            let reused = Finder::new(input);
            let mut fresh = Index::default();
            fresh.init(Index::width(input.len()));
            fresh.extend(input);
            let tail = &input[input.len() - 3..];
            let value = u32::from_le_bytes([tail[0], tail[1], tail[2], 0]);
            fresh
                .short
                .push(fresh.triples[hash(value, fresh.bits.min(15))]);
            fresh.prev.push(NONE);
            assert_eq!(reused.index.prev, fresh.prev);
            assert_eq!(reused.index.short, fresh.short);
            assert_eq!(reused.index.pairs, fresh.pairs);
        }
    }

    #[test]
    fn plz_two_byte_match_must_beat_the_inline_literal_price() {
        let mut raw: Vec<u8> = (0..32).collect();
        raw.extend([0, 1]);
        let finder = Finder::new(&raw);
        let mut parser = Forward::new(&finder);
        let mut model = Prices {
            ll: [0; 256],
            ml: [0; 256],
            distance: [[0; 256]; 4],
            align: [0; 256],
            literal: vec![[8 * BIT; 256]],
            mode: super::super::DIRECT,
        };
        let pair = parser.reparse(&model);
        assert_eq!(
            (pair[0].literals, pair[0].matched, pair[0].distance),
            (32, 2, 32)
        );
        model.align[0] = 10 * BIT;
        model.literal[0][0] = BIT;
        let literals = parser.reparse(&model);
        assert_eq!((literals[0].literals, literals[0].matched), (34, 0));
    }

    #[test]
    fn plz_matches_the_last_three_bytes() {
        let data = b"abc0123456789defghijklmnopqrstuvwxyzabc";
        let finder = Finder::new(data);
        let pos = data.len() - 3;
        let hit = finder.best(pos, RECENT, search_for(data));
        assert_eq!((hit.len, hit.distance), (3, pos));
    }

    #[test]
    fn plz_forward_cache_reuses_only_matches_from_the_same_block() {
        let bytes = b"abcabcabxabcabcabcXabcabcabxabcabcabcY".repeat(90);
        let finder = Finder::new(&bytes);
        let mut parser = Forward::new(&finder);
        for &i in &[0, 5, 14, 111, 34, 111, 884, 0, bytes.len() - 3] {
            let expected = Forward::new(&finder).cache.matches(&finder, i).to_vec();
            assert_eq!(parser.cache.matches(&finder, i), expected);
        }
        // Once the cache is full, transient searches must not overwrite
        // previously saved spans or retain stale matches at the next byte.
        let cached = parser.cache.matches(&finder, 14).to_vec();
        parser.cache.used = bytes.len() * 4;
        parser.cache.pairs.resize(parser.cache.used, (0, 0));
        for i in [31, 32, 31] {
            let expected = Forward::new(&finder).cache.matches(&finder, i).to_vec();
            assert!(!expected.is_empty());
            assert_eq!(parser.cache.matches(&finder, i), expected);
            assert_eq!(parser.cache.spans[i].0, NONE);
            assert_eq!(parser.cache.matches(&finder, 14), cached);
        }
    }
}
