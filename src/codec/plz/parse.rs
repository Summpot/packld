//! Match selection for PLZ blocks.
use super::{
    ALIGN_LOG, ALIGNED, DELTA, LITERAL_LOG, ORDER1, RECENT, SEQUENCE_LOG, Table, context,
    distance_code, encoder, previous_byte, remember,
};

use std::cell::Cell;

#[derive(PartialEq, Eq)]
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
    static DP: Cell<Workspace> = Cell::default();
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

    pub(super) fn prefix(bytes: &[u8], chunk: usize) -> Self {
        let _timer = encoder::FINDER.time();
        let mut index = Self::default();
        index.init(Self::width(bytes.len() + chunk), None);
        index.extend(bytes);
        index
    }

    fn init(&mut self, bits: u32, prefix: Option<&Index>) {
        self.bits = bits;
        // A short last chunk can use a different hash width. In that
        // case rebuild it with the original width to preserve collisions.
        if let Some(p) = prefix.filter(|p| p.bits == bits) {
            self.heads.clone_from(&p.heads);
            self.triples.clone_from(&p.triples);
            self.pair_head.clone_from(&p.pair_head);
            self.prev.clone_from(&p.prev);
            self.short.clone_from(&p.short);
            self.pairs.clone_from(&p.pairs);
        } else {
            reset(&mut self.heads, 1 << bits, NONE);
            reset(&mut self.triples, 1 << bits.min(15), NONE);
            reset(&mut self.pair_head, 65536, NONE);
            self.prev.clear();
            self.short.clear();
            self.pairs.clear();
        }
    }

    // Only index complete windows. The suffix supplies the bytes for
    // windows that straddle the prefix boundary.
    fn extend(&mut self, bytes: &[u8]) {
        let bits = self.bits;
        self.pairs.reserve(bytes.len() - self.pairs.len());
        for (i, b) in bytes.windows(2).enumerate().skip(self.pairs.len()) {
            let key = u16::from_le_bytes([b[0], b[1]]) as usize;
            self.pairs
                .push(std::mem::replace(&mut self.pair_head[key], i as u32));
        }
        self.prev.reserve(bytes.len() - self.prev.len());
        self.short.reserve(bytes.len() - self.short.len());
        for (i, word) in bytes.windows(4).enumerate().skip(self.prev.len()) {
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
    start: usize,
    index: Index,
    depth: usize,
}

impl Drop for Finder<'_> {
    fn drop(&mut self) {
        INDEX.set(std::mem::take(&mut self.index));
    }
}

impl<'a> Finder<'a> {
    pub(super) fn new(bytes: &'a [u8], start: usize, prefix: Option<&Index>) -> Self {
        let _timer = encoder::FINDER.time();
        let mut index = INDEX.take();
        let bits = Index::width(bytes.len());
        index.init(bits, prefix);
        index.extend(bytes);
        // A three-byte match may end exactly at the block boundary.
        let tail = &bytes[bytes.len() - 3..];
        let value = u32::from_le_bytes([tail[0], tail[1], tail[2], 0]);
        index.short.push(index.triples[hash(value, bits.min(15))]);
        index.prev.push(NONE);
        Self {
            bytes,
            start,
            index,
            // A short index rarely has long chains. Include history
            // here because every hit can lead back into the prefix.
            depth: if bytes.len() <= 64 * 1024 { 128 } else { 64 },
        }
    }

    // Check one position in eight against the full index. A block with
    // fewer than one repeated four-byte prefix per KiB of sampled input
    // is unlikely to pay for a match search.
    pub(super) fn sparse(&self) -> bool {
        let threshold = (self.bytes.len() - self.start) / 8192;
        if threshold == 0 {
            return false;
        }
        let mut hits = 0;
        for i in (self.start..self.index.prev.len() - 1).step_by(8) {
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
        recent: [usize; 4],
        depth: usize,
        next: Match,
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
            // Reuse the LCP at the next position when walking backwards.
            // This keeps long runs and repeated regions linear in length.
            let len = if next.distance == pos - at && self.bytes[pos] == self.bytes[at] {
                next.len + 1
            } else {
                common(self.bytes, pos, at)
            };
            if len > *longest
                && (len >= 3 || (len == 2 && (cost <= 4 || pos - at <= SHORT_DISTANCE)))
            {
                offer(len, pos - at, cost);
                *longest = len;
            }
            len >= NICE_LEN || pos + len == self.bytes.len()
        };
        for (i, distance) in recent.into_iter().enumerate() {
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
        self.matches(pos, recent, 32, Match::default(), |len, distance, cost| {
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
        let search = search_for(&self.bytes[self.start..]);
        let mut parsed = Vec::new();
        let mut recent = RECENT;
        let mut pos = self.start;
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
    ll: [[u32; 256]; 4],
    ml: [u32; 256],
    distance: [[u32; 256]; 4],
    align: [u32; 256],
    literal: Vec<[u32; 256]>,
    map: [u8; 256],
    mode: u8,
    history: Vec<[usize; 4]>,
}

impl Prices {
    pub(super) fn new(
        tables: &[Table],
        bytes: &[Table],
        mode: u8,
        parsed: &[Sequence],
        map: [u8; 256],
    ) -> Self {
        let mut recent = RECENT;
        let history = parsed
            .iter()
            .map(|s| {
                let old = recent;
                remember(&mut recent, s.distance as usize);
                old
            })
            .collect();
        Self {
            ll: std::array::from_fn(|i| prices(&tables[i], SEQUENCE_LOG)),
            ml: prices(&tables[4], SEQUENCE_LOG),
            distance: std::array::from_fn(|i| prices(&tables[5 + i], SEQUENCE_LOG)),
            align: prices(&tables[9], ALIGN_LOG),
            literal: if mode == ORDER1 {
                let fallback = prices(bytes.last().unwrap(), LITERAL_LOG);
                bytes[..bytes.len() - 1]
                    .iter()
                    .map(|t| {
                        let mut row = prices(t, 8);
                        for i in 0..256 {
                            if i == 255 || t[i].1 == 0 {
                                row[i] = row[255] + fallback[i];
                            }
                        }
                        row
                    })
                    .collect()
            } else {
                bytes.iter().map(|t| prices(t, LITERAL_LOG)).collect()
            },
            map,
            mode,
            history,
        }
    }
}

// The high half is the cost and the low half breaks ties by position.
// Only complete groups of eight need sparse-table entries. At most two
// partial groups are scanned at either end of a long length interval.
const INF: u64 = u64::MAX;
const GROUP: usize = 8;
#[derive(Default)]
struct Workspace {
    suffix: Minima,
    matches: Minima,
    prefix: Vec<u32>,
    literals: Vec<u8>,
    hit: Vec<[(u32, u32); 2]>,
    choice: Vec<u32>,
}

#[derive(Default)]
struct Minima {
    points: Vec<u64>,
    levels: Vec<Vec<u64>>,
}

impl Minima {
    fn reset(&mut self, n: usize) {
        let groups = (n + 1) / GROUP;
        reset(&mut self.points, n + 1, INF);
        let count = groups.ilog2() as usize + 1;
        while self.levels.len() < count {
            self.levels.push(Vec::new());
        }
        // insert stops at the last level that fits the current group count.
        for level in &mut self.levels[..count] {
            reset(level, groups, INF);
        }
    }

    fn insert(&mut self, i: usize, cost: u32) {
        self.points[i] = (u64::from(cost) << 32) | i as u64;
        if i.is_multiple_of(GROUP) && i + GROUP <= self.points.len() {
            let j = i / GROUP;
            let mut best = *self.points[i..i + GROUP].iter().min().unwrap();
            self.levels[0][j] = best;
            for level in 1..self.levels.len() {
                if j + (1 << level) > self.levels[0].len() {
                    break;
                }
                best = best.min(self.levels[level - 1][j + (1 << (level - 1))]);
                self.levels[level][j] = best;
            }
        }
    }

    fn range(&self, lo: usize, end: usize) -> u64 {
        let a = lo.div_ceil(GROUP);
        let b = end / GROUP;
        if a >= b {
            return *self.points[lo..end].iter().min().unwrap();
        }
        let k = (b - a).ilog2() as usize;
        let middle = self.levels[k][a].min(self.levels[k][b - (1 << k)]);
        self.points[lo..a * GROUP]
            .iter()
            .chain(&self.points[b * GROUP..end])
            .fold(middle, |best, &item| best.min(item))
    }
}

impl Finder<'_> {
    // D[i] is the cheapest complete parse of the suffix at i. M[j] is
    // the cheapest match starting at j, including D at its endpoint.
    // D[i] = min_j LL(j-i) + prefix[j] - prefix[i] + M[j]. Inserting
    // prefix[j] + M[j] lets each logarithmic length bucket use one RMQ.
    // Recent offsets and context prices are frozen from the preceding
    // pass. The chosen path is always recoded with its true history.
    pub(super) fn reparse(&self, prices: &Prices, parsed: &[Sequence]) -> Vec<Sequence> {
        let _timer = encoder::REPARSE.time();
        let n = self.bytes.len();
        let mut scratch = DP.take();
        let Workspace {
            prefix,
            literals,
            suffix,
            matches,
            hit,
            choice,
        } = &mut scratch;
        reset(prefix, self.start + 1, 0);
        prefix.reserve(n - self.start);
        literals.clear();
        for (s, recent) in parsed.iter().zip(&prices.history) {
            let start = prefix.len() - 1;
            for i in start..start + (s.literals + s.matched) as usize {
                let b = self.bytes[i];
                let symbol = if prices.mode == DELTA && i >= recent[0] {
                    b.wrapping_sub(self.bytes[i - recent[0]])
                } else {
                    b
                };
                let model = if prices.mode == ORDER1 {
                    (prices.map[previous_byte(self.bytes, i) as usize] & 15) as usize
                } else {
                    context(prices.mode, literals.len(), literals)
                };
                prefix.push(prefix[i] + prices.literal[model][symbol as usize]);
                if i - start < s.literals as usize {
                    literals.push(b);
                }
            }
        }
        suffix.reset(n);
        matches.reset(n);
        // The distance row changes for a zero-length literal run. The
        // interval minima hold the positive-run price and D[i] checks
        // the zero-run alternative separately.
        reset(hit, n + 1, [(0, 0); 2]);
        reset(choice, n, 0);
        let mut ml = [0; 64];
        for (i, cost) in ml.iter_mut().enumerate() {
            *cost = prices.ml[i];
            if i >= 16 {
                let w = i.ilog2();
                *cost = (*cost).min(prices.ml[60 + w as usize] + BIT * w);
            }
        }
        let mut bound = [u32::MAX; 22];
        for w in (4..=20).rev() {
            bound[w] = bound[w + 1]
                .min(prices.ll.iter().map(|t| t[12 + w]).min().unwrap() + BIT * w as u32);
        }
        suffix.insert(n, 0);
        let terminal = prefix[n] + prices.ml[0] + prices.distance[2][0];
        matches.insert(n, terminal);
        let mut cheapest = terminal;
        let mut next = Match::default();
        let mut i = n;
        for (sequence, &recent) in parsed.iter().zip(&prices.history).rev() {
            let start = i - (sequence.literals + sequence.matched) as usize;
            while i > start {
                i -= 1;
                let mut score = [u32::MAX; 2];
                let mut longest = Match::default();
                self.matches(i, recent, self.depth, next, |len, distance, _| {
                    let (code, width) = distance_code(recent, distance);
                    let base = BIT * width
                        + if code >= ALIGNED {
                            prices.align[distance & 15]
                        } else {
                            0
                        };
                    let mut first =
                        (longest.len + 1).max(if distance <= SHORT_DISTANCE || code < 4 {
                            2
                        } else {
                            3
                        });
                    longest = Match {
                        len,
                        distance,
                        score: 0,
                    };
                    while first <= len {
                        let v = first - 2;
                        let (edge, price, last) = if v < 64 {
                            (suffix.points[i + first], ml[v], first)
                        } else {
                            let w = v.ilog2();
                            let last = len.min((2 << w) + 1);
                            (
                                suffix.range(i + first, i + last + 1),
                                prices.ml[60 + w as usize] + BIT * w,
                                last,
                            )
                        };
                        let cost = base + price + (edge >> 32) as u32;
                        for (j, best) in score.iter_mut().enumerate() {
                            let cost = cost + prices.distance[2 * usize::from(v < 2) + j][code];
                            if cost < *best {
                                *best = cost;
                                hit[i][j] = (edge as u32 - i as u32, distance as u32);
                            }
                        }
                        first = last + 1;
                    }
                });
                next = longest;
                let value = score[0].saturating_add(prefix[i]);
                matches.insert(i, value);
                cheapest = cheapest.min(value);
                let ll =
                    &prices.ll[(prices.map[previous_byte(self.bytes, i) as usize] >> 4) as usize];
                let mut best = score[1].saturating_add(prefix[i] + ll[0]);
                choice[i] = i as u32;
                let mut l = 1;
                while l <= n - i {
                    let (edge, price, last) = if l < 16 {
                        (matches.points[i + l], ll[l], l)
                    } else {
                        let w = l.ilog2();
                        if best <= cheapest.saturating_add(bound[w as usize]) {
                            break;
                        }
                        let last = (n - i).min((2 << w) - 1);
                        (
                            matches.range(i + l, i + last + 1),
                            ll[12 + w as usize] + BIT * w,
                            last,
                        )
                    };
                    let cost = ((edge >> 32) as u32).saturating_add(price);
                    if cost < best {
                        best = cost;
                        choice[i] = edge as u32;
                    }
                    l = last + 1;
                }
                suffix.insert(i, best - prefix[i]);
            }
        }
        let mut result = Vec::new();
        let mut prev = 1;
        while i < n {
            let j = choice[i] as usize;
            let (matched, distance) = hit[j][usize::from(i == j)];
            if matched != 0 {
                prev = distance;
            }
            result.push(Sequence {
                literals: (j - i) as u32,
                matched,
                distance: prev,
            });
            i = j + matched as usize;
        }
        DP.set(scratch);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefix_and_reused_scratch_match_a_fresh_index() {
        let mut bytes: Vec<_> = (0..16384).map(|i| (i * 17 + i / 23) as u8).collect();
        let start = 4000;
        // Repeated windows straddle the join. Vary suffix length across
        // power-of-two boundaries, then grow again on the same worker.
        bytes.copy_within(start - 3..start + 8, start + 53);
        let prefix = Index::prefix(&bytes[..start], 4096);
        for size in [4096, 10000, 32, 3973, 4096] {
            let input = &bytes[..start + size];
            let indexed = Finder::new(input, start, Some(&prefix));
            let fresh = Finder::new(input, start, None);
            assert_eq!(indexed.index.prev, fresh.index.prev);
            assert_eq!(indexed.index.short, fresh.index.short);
            assert_eq!(indexed.index.pairs, fresh.index.pairs);
        }
    }

    #[test]
    fn plz_two_byte_match_must_beat_the_inline_literal_price() {
        let mut raw: Vec<u8> = (0..32).collect();
        raw.extend([0, 1]);
        let finder = Finder::new(&raw, 0, None);
        let seed = [Sequence {
            literals: 34,
            matched: 0,
            distance: 1,
        }];
        let mut model = Prices {
            ll: [[0; 256]; 4],
            ml: [0; 256],
            distance: [[0; 256]; 4],
            align: [0; 256],
            literal: vec![[8 * BIT; 256]; 16],
            map: std::array::from_fn(|i| (i >> 4) as u8),
            mode: ORDER1,
            history: vec![RECENT],
        };
        let pair = finder.reparse(&model, &seed);
        assert_eq!(
            (pair[0].literals, pair[0].matched, pair[0].distance),
            (32, 2, 32)
        );
        model.align[0] = 10 * BIT;
        model.literal[1][0] = BIT;
        let literals = finder.reparse(&model, &seed);
        assert_eq!((literals[0].literals, literals[0].matched), (34, 0));
    }

    #[test]
    fn plz_matches_the_last_three_bytes() {
        let data = b"abc0123456789defghijklmnopqrstuvwxyzabc";
        let finder = Finder::new(data, 0, None);
        let pos = data.len() - 3;
        let hit = finder.best(pos, RECENT, search_for(data));
        assert_eq!((hit.len, hit.distance), (3, pos));
    }

    #[test]
    fn plz_suffix_minima_include_partial_groups_and_long_intervals() {
        let n = 513;
        let mut minima = Minima::default();
        minima.reset(n);
        for start in (0..=n).rev() {
            let cost = ((start * 137 + start * start) % 89) as u32;
            minima.insert(start, cost);
            let mut best = INF;
            for end in start..=n {
                best = best.min(minima.points[end]);
                assert_eq!(minima.range(start, end + 1), best);
            }
        }
    }
}
