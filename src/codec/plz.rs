//! PLZ v5 uses four rANS lanes for literals, lengths and distances.
//! See plz.md for the wire format and runtime/plz.c for the decoder.

#[path = "plz/encoder.rs"]
pub(crate) mod encoder;
#[path = "plz/parse.rs"]
mod parse;
#[path = "plz/phrases.rs"]
mod phrases;

use parse::{Finder, Forward, Prices, Sequence};

type SequenceCode = [u8; 3];

// Approximate log2 in sixteenths of a bit without host-dependent floats.
fn log_cost(n: u32) -> i32 {
    let bits = n.ilog2();
    (16 * bits + ((n << 4) >> bits) - 16) as i32
}

const LANES: usize = 4;
const SEQUENCE_LOG: u32 = 8;
const LITERAL_LOG: u32 = 9;
const DIRECT: u8 = 0x50;
const DELTA: u8 = 0x51;
const REPEAT: u8 = 0x52;
const POSITION: u8 = 0x53;
const PREVIOUS: u8 = 0x54;
const ALIGN_LOG: u32 = 6;
const ALIGNED: usize = 11;
const RECENT: [usize; 4] = [1, 4, 8, 16];

fn context(mode: u8, i: usize, literals: &[u8]) -> usize {
    match mode {
        POSITION => i & 3,
        PREVIOUS if i >= LANES => (literals[i - LANES] >> 6) as usize,
        _ => 0,
    }
}

const INITIAL: u32 = 1 << 16;

fn distance_code(recent: [usize; 4], distance: usize) -> (usize, u32) {
    if let Some(index) = recent.iter().position(|&item| item == distance) {
        return (index, 0);
    }
    // Slots 1..7 cover distances below 16. The same one-bit mantissa
    // encodes the quotient of larger distances, with align4 for the rest.
    let (base, n) = if distance >= 16 {
        (10, distance >> 4)
    } else {
        (3, distance)
    };
    let width = n.ilog2().saturating_sub(1);
    (base + 2 * width as usize + (n >> width), width)
}

fn remember(recent: &mut [usize; 4], distance: usize) {
    let index = recent.iter().position(|&v| v == distance).unwrap_or(3);
    recent.copy_within(..index, 1);
    recent[0] = distance;
}

// Integer normalization makes output reproducible across hosts. Preserve a
// nonzero mass for every symbol that occurs, including very rare literals.
fn frequencies(mut counts: [u32; 256], log: u32) -> [u32; 256] {
    let scale = 1u32 << log;
    // Joint counts can cover many chunks. Bound products used for
    // normalization without deleting the last occurrence of a symbol.
    let mut total: u32 = counts.iter().sum();
    if total > 1 << 20 {
        let shift = total.ilog2() - 19;
        counts = counts.map(|n| n.div_ceil(1 << shift));
        total = counts.iter().sum();
    }
    if total == 0 {
        counts[0] = 1;
        total = 1;
    }
    let mut freq = counts.map(|n| {
        if n == 0 {
            0
        } else {
            ((n * scale + total / 2) / total).max(1)
        }
    });
    let mut sum: u32 = freq.iter().sum();
    while sum != scale {
        let shrink = sum > scale;
        // Approximate the change in coding cost per slot using the
        // frequency halfway between the two allocations. Compare the
        // ratios by cross multiplication (at most 2^20 * 1025).
        let midpoint = |i: usize| {
            if shrink {
                2 * freq[i] - 1
            } else {
                2 * freq[i] + 1
            }
        };
        let index = (0..256)
            .filter(|&i| if shrink { freq[i] > 1 } else { counts[i] > 0 })
            .max_by(|&i, &j| {
                let order = (counts[i] * midpoint(j)).cmp(&(counts[j] * midpoint(i)));
                if shrink { order.reverse() } else { order }
            })
            .unwrap();
        if shrink {
            freq[index] -= 1;
            sum -= 1;
        } else {
            freq[index] += 1;
            sum += 1;
        }
    }
    freq
}

type Table = [(u32, u32); 256];

struct Rans {
    states: [u32; LANES],
    words: Vec<u16>,
    header: Vec<u8>,
}

// Table 0: literal lengths/phrases, 1: match lengths, 2..=5: distances, 6: align4.
type Models = Vec<Table>;

fn distance_table([l, m, _]: SequenceCode) -> usize {
    2 + 2 * usize::from(m < 2) + usize::from(l == 0)
}

impl Rans {
    fn sequences(&mut self, sequences: &[SequenceCode], align: &[u8]) -> Models {
        let mut counts = vec![[0; 256]; 7];
        for &item in sequences {
            let [l, m, d] = item;
            counts[0][l as usize] += 1;
            if l < phrases::FIRST {
                counts[1][m as usize] += 1;
                counts[distance_table(item)][d as usize] += 1;
            }
        }
        for &low in align {
            counts[6][low as usize] += 1;
        }
        counts
            .into_iter()
            .enumerate()
            .map(|(i, c)| self.counted_table(c, if i == 6 { ALIGN_LOG } else { SEQUENCE_LOG }))
            .collect()
    }

    fn sequence(&mut self, item: SequenceCode, tables: &[Table], align: &mut &[u8]) {
        if item[0] < phrases::FIRST {
            if item[2] as usize >= ALIGNED {
                self.emit(
                    1,
                    ALIGN_LOG,
                    tables[6][*align.split_off_last().unwrap() as usize],
                );
            }
            self.emit(
                2,
                SEQUENCE_LOG,
                tables[distance_table(item)][item[2] as usize],
            );
            self.emit(1, SEQUENCE_LOG, tables[1][item[1] as usize]);
        }
        self.emit(0, SEQUENCE_LOG, tables[0][item[0] as usize]);
    }

    fn staged(sequences: &[SequenceCode], mut align: &[u8]) -> (Self, Models) {
        let mut seq = Self::new([INITIAL; LANES]);
        let tables = seq.sequences(sequences, align);
        for &item in sequences.iter().rev() {
            seq.sequence(item, &tables, &mut align);
        }
        debug_assert!(align.is_empty());
        (seq, tables)
    }

    fn new(states: [u32; LANES]) -> Self {
        Self {
            states,
            words: Vec::new(),
            header: Vec::new(),
        }
    }

    fn counted_table(&mut self, counts: [u32; 256], log: u32) -> Table {
        let mut table = [(0, 0); 256];
        let mut start = 0;
        let mut zeros = 0;
        for (sym, n) in frequencies(counts, log).into_iter().enumerate() {
            if n == 0 {
                zeros += 1;
                continue;
            }
            // A single byte can describe a short skip followed by a
            // frequency of 1..4, common in quantized Order-1 rows.
            while zeros > 16 || (zeros != 0 && n > 4) {
                let run = zeros.min(62);
                self.header.push(if run == 1 { 0 } else { 129 + run as u8 });
                zeros -= run;
            }
            if zeros != 0 {
                self.header
                    .push(192 + ((n - 1) as u8) * 16 + (zeros - 1) as u8);
                zeros = 0;
            } else if n < 128 {
                self.header.push(n as u8);
            } else {
                self.header.extend([0x80 | (n >> 8) as u8, n as u8]);
            }
            table[sym] = (start, n);
            start += n;
            if start == 1 << log {
                break;
            }
        }
        table
    }

    fn emit(&mut self, lane: usize, log: u32, (start, freq): (u32, u32)) {
        let x = &mut self.states[lane];
        if (*x >> (32 - log)) >= freq {
            self.words.push(*x as u16);
            *x >>= 16;
        }
        *x = ((*x / freq) << log) + (*x % freq) + start;
    }

    fn literals(&self, bytes: &[u8], mode: u8) -> (Self, Vec<Table>) {
        let mut rans = Self::new(self.states);
        let mut counts = vec![[0; 256]; if mode >= POSITION { 4 } else { 1 }];
        for (i, &b) in bytes.iter().enumerate() {
            counts[context(mode, i, bytes)][b as usize] += 1;
        }
        let tables = counts
            .into_iter()
            .map(|counts| rans.counted_table(counts, LITERAL_LOG))
            .collect::<Vec<_>>();
        for (i, &b) in bytes.iter().enumerate().rev() {
            let table = &tables[context(mode, i, bytes)];
            rans.emit(i & 3, LITERAL_LOG, table[b as usize]);
        }
        (rans, tables)
    }

    fn size(&self) -> usize {
        self.header.len() + self.words.len() * 2
    }
}

#[derive(Default)]
struct Stream {
    align: Vec<u8>,
    literals: Vec<u8>,
    residuals: Vec<u8>,
    extras: Vec<u8>,
    bits: u32,
    pending: u32,
}

impl Stream {
    fn extra(&mut self, value: usize, width: u32) {
        self.pending |= ((value as u32) & ((1 << width) - 1)) << (self.bits % 8);
        let mut available = self.bits % 8 + width;
        self.bits += width;
        while available >= 8 {
            self.extras.push(self.pending as u8);
            self.pending >>= 8;
            available -= 8;
        }
    }

    fn extended(&mut self, value: usize, base: u8) -> u8 {
        let width = value.ilog2();
        self.extra(value, width);
        base + width as u8
    }

    fn record(&mut self, input: &[u8], parsed: &[Sequence]) -> Vec<SequenceCode> {
        let mut lengths = [0u32; 64];
        for item in parsed {
            if let Some(count) = lengths.get_mut(item.match_value()) {
                *count += 1;
            }
        }
        // Reserve a dedicated symbol for lengths 16..63 only when
        // their expected mass is at least half a sequence table slot.
        let threshold = (parsed.len() as u32).div_ceil(2 << SEQUENCE_LOG);
        let mut recent = RECENT;
        let mut pos = 0;
        let sequences = parsed
            .iter()
            .map(|item| {
                let l = item.literals as usize;
                let m = item.match_value();
                self.literals.extend_from_slice(&input[pos..pos + l]);
                for i in pos..pos + l {
                    let prediction = if i >= recent[0] {
                        input[i - recent[0]]
                    } else {
                        0
                    };
                    self.residuals.push(input[i].wrapping_sub(prediction));
                }
                pos += l + item.matched as usize;
                let ll = if l < 16 {
                    l as u8
                } else {
                    self.extended(l, 12)
                };
                let ml = if m < 16 || (m < 64 && lengths[m] >= threshold) {
                    m as u8
                } else {
                    self.extended(m, 60)
                };
                let distance = item.distance as usize;
                let (code, width) = distance_code(recent, distance);
                if code >= ALIGNED {
                    self.align.push((distance & 15) as u8);
                    self.extra(distance >> 4, width);
                } else {
                    self.extra(distance, width);
                }
                remember(&mut recent, distance);
                [ll, ml, code as u8]
            })
            .collect::<Vec<_>>();
        debug_assert_eq!(pos, input.len());
        if !self.bits.is_multiple_of(8) {
            self.extras.push(self.pending as u8);
        }
        sequences
    }

    fn encode(
        mut self,
        input: &[u8],
        parsed: &[Sequence],
        estimate: bool,
        candidates: &mut Candidates,
    ) -> Option<Prices> {
        let _timer = encoder::RANS_EMIT.time();
        let sequences = self.record(input, parsed);
        let (mut seq, tables) = Rans::staged(&sequences, &self.align);
        let mut dict = Vec::new();
        let mut tokens = sequences.len();
        let mut symbols = sequences.len() * 3;
        // A narrow distance alphabet makes repeated triples likely. Use
        // the independent tables for parsing even when a phrase wins.
        let regular = sequences.len() >= 128
            && sequences.iter().filter(|s| s[2] < 4).count() * 2 >= sequences.len();
        if regular {
            phrases::candidates(&sequences, |plan| {
                let (candidate, _) = Rans::staged(&plan.codes, &self.align);
                if candidate.size() + plan.dict.len() * 2 < seq.size() + dict.len() * 2 {
                    seq = candidate;
                    dict = plan.dict;
                    tokens = plan.codes.len();
                    symbols = plan.codes.len()
                        + 2 * plan.codes.iter().filter(|s| s[0] < phrases::FIRST).count();
                }
            });
        }

        // Each match, even a two-byte one, runs the sequence loop. Phrases
        // save entropy symbols but still have to expand all their matches.
        let sequence_work = 6 * sequences.len() + 2 * symbols + self.align.len();
        let n = self.literals.len();
        let fixed = 28 + self.extras.len() + 2 * dict.len();
        let mut baseline = usize::MAX;
        let mut mode = DIRECT;
        let mut byte_tables = Vec::new();
        for kind in [DIRECT, POSITION, PREVIOUS, DELTA] {
            if matches!(kind, POSITION | PREVIOUS) && n < 256 {
                continue;
            }
            let bytes = if kind == DELTA {
                &self.residuals
            } else {
                &self.literals
            };
            let (lit, models) = seq.literals(bytes, kind);
            let size = seq.size() + lit.size();
            if size < baseline {
                baseline = size;
                mode = kind;
                byte_tables = models;
            }
            let work = sequence_work + literal_work(kind, n, seq.header.len() + lit.header.len());
            candidates.add(fixed + size, work, || {
                self.finish(kind, tokens, &dict, &seq, lit)
            });
        }
        estimate.then(|| Prices::new(&tables, &byte_tables, mode))
    }

    fn finish(
        &self,
        mode: u8,
        tokens: usize,
        dict: &[u16],
        seq: impl std::borrow::Borrow<Rans>,
        lit: Rans,
    ) -> Vec<u8> {
        let seq = seq.borrow();
        let mut out =
            Vec::with_capacity(28 + self.extras.len() + seq.size() + lit.size() + dict.len() * 2);
        out.push(mode);
        out.extend_from_slice(&self.bits.to_le_bytes());
        out.extend_from_slice(
            &(self.literals.len() as u32 | ((dict.len() as u32) << 24)).to_le_bytes(),
        );
        out.extend_from_slice(&(tokens as u32).to_le_bytes()[..3]);
        for word in dict {
            out.extend_from_slice(&word.to_le_bytes());
        }
        out.extend_from_slice(&seq.header);
        out.extend_from_slice(&lit.header);
        out.extend_from_slice(&self.extras);
        for word in lit
            .words
            .into_iter()
            .rev()
            .chain(seq.words.iter().rev().copied())
        {
            out.extend_from_slice(&word.to_le_bytes());
        }
        for state in lit.states {
            out.extend_from_slice(&state.to_le_bytes());
        }
        out
    }
}

// All models stage four independent literals at a time. DELTA also
// reconstructs a predictor, sometimes with a serial dependency. Table setup
// scales with encoded frequencies and expanded slots. The seven sequence
// tables have the same slot count in every candidate.
fn literal_work(mode: u8, n: usize, header: usize) -> usize {
    let (cost, slots) = match mode {
        DELTA => (3, 512),
        POSITION | PREVIOUS => (2, 4 * 512),
        _ => (2, 512),
    };
    cost * n + 3 * header + slots / 2
}

struct Candidate {
    bytes: Vec<u8>,
    score: usize,
}

impl Candidate {
    fn prefer(&self, other: &Self) -> bool {
        (self.score, self.bytes.len()) < (other.score, other.bytes.len())
    }
}

#[derive(Default)]
struct Candidates(Vec<Candidate>);

impl Candidates {
    fn add(&mut self, size: usize, work: usize, encode: impl FnOnce() -> Vec<u8>) {
        // A later parse can lower the size floor. Keep smaller alternatives
        // and apply one budget to the whole block, never to successive pairs.
        let smallest = self.0.iter().map(|c| c.bytes.len()).fold(size, usize::min);
        let span = smallest.next_multiple_of(8);
        // Allow at most 0.5% extra, in whole alignment units.
        let limit = span + (span / 200 / 8) * 8;
        // Require a meaningful gain even inside the budget. One extra
        // aligned byte should pay for several literal operations.
        let score = work + 8 * size.next_multiple_of(8);
        if size > limit
            || self
                .0
                .iter()
                .any(|c| c.bytes.len() <= size && c.score <= score)
        {
            return;
        }
        self.0
            .retain(|c| c.bytes.len() <= limit && (c.bytes.len() < size || c.score < score));
        let bytes = encode();
        debug_assert_eq!(bytes.len(), size);
        self.0.push(Candidate { bytes, score });
    }

    fn smallest(&self) -> usize {
        self.0.iter().map(|c| c.bytes.len()).min().unwrap()
    }

    fn select(self) -> Vec<u8> {
        self.0
            .into_iter()
            .reduce(|a, b| if b.prefer(&a) { b } else { a })
            .unwrap()
            .bytes
    }
}

// Compare serialized sizes before the decode preference. A new offset
// history can take a second pass to settle. Further passes need a gain
// of at least one aligned word and 0.25% of the preceding size.
fn refine(before: usize, after: usize) -> bool {
    before - after >= before.div_ceil(400).max(8)
}

pub(super) fn compress(input: &[u8], limit: usize) -> Vec<u8> {
    assert!(input.len() <= 1 << 20);
    if input.len() <= 2 {
        return input.to_vec();
    }
    if input.iter().all(|&byte| byte == input[0]) {
        return vec![REPEAT, input[0]];
    }
    if input.len() < 32 {
        return input.to_vec();
    }
    let finder = Finder::new(input);
    let literals = [Sequence::literals(input.len())];
    let mut candidates = Candidates::default();
    if finder.sparse() {
        Stream::default().encode(input, &literals, false, &mut candidates);
        return candidates.select();
    }
    let initial = finder.parse();
    let runs = initial.len();
    let mut prices = Stream::default().encode(input, &initial, runs > 1, &mut candidates);
    let initial_size = candidates.smallest();
    if runs <= 1 || (runs * 8 >= input.len() && initial_size * 32 <= input.len()) {
        return candidates.select();
    }
    // A literal-only alternative avoids matches that cost more than the
    // information they replace. With a wide alphabet, skip this trial
    // when matches have already saved more than half the block.
    if initial_size * 4 >= input.len()
        && runs * 64 >= input.len()
        && (initial_size * 2 >= input.len() || !parse::wide_alphabet(input))
    {
        Stream::default().encode(input, &literals, false, &mut candidates);
        if candidates.smallest() * 16 < initial_size * 15 {
            return candidates.select();
        }
    }
    let size = candidates.smallest();
    if size > limit * 2 || (runs * 256 < input.len() && size >= input.len()) {
        return candidates.select();
    }
    // Reprice from actual serialized parses. Keep the whole candidate
    // set so even a worse pass can seed a better model without losing
    // the smallest or fastest earlier stream.
    let mut parser = Forward::new(&finder);
    let mut previous = initial;
    for pass in 1..=6 {
        let Some(model) = &prices else { break };
        let parsed = parser.reparse(model);
        if parsed == previous {
            break;
        }
        let before = candidates.smallest();
        prices = Stream::default().encode(input, &parsed, true, &mut candidates);
        previous = parsed;
        if pass >= 2 && !refine(before, candidates.smallest()) {
            break;
        }
    }
    // On match-heavy blocks, try one lower-work parse using the final
    // model. It competes within the same global 0.5% size allowance.
    if previous.len() * 32 >= input.len()
        && candidates.smallest() * 8 >= input.len()
        && let Some(mut model) = prices
    {
        model.prefer_fewer_sequences();
        let parsed = parser.reparse(&model);
        if parsed != previous {
            Stream::default().encode(input, &parsed, false, &mut candidates);
        }
    }
    candidates.select()
}

#[cfg(test)]
#[path = "plz/reference.rs"]
pub(crate) mod reference;

#[cfg(test)]
pub(super) fn try_decompress(input: &[u8], size: usize) -> Option<Vec<u8>> {
    reference::decode(input, size)
}

#[cfg(test)]
pub(super) fn decompress(input: &[u8], size: usize) -> Vec<u8> {
    try_decompress(input, size).expect("invalid PLZ stream")
}

#[cfg(test)]
#[test]
fn plz_reparse_stops_at_convergence() {
    for (before, gain) in [(500, 8), (4096, 11), (40000, 100)] {
        assert!(!refine(before, before));
        assert!(!refine(before, before + 1 - gain));
        assert!(refine(before, before - gain));
    }
}

#[cfg(test)]
#[test]
fn plz_decode_budget_tracks_the_smallest_parse() {
    // The fastest stream fits against the middle parse only.
    for sizes in [[8041, 8040, 7999], [7999, 8040, 8041]] {
        let mut candidates = Candidates::default();
        for size in sizes {
            let work = (8100 - size) * 100;
            candidates.add(size, work, || vec![0; size]);
        }
        assert_eq!(candidates.select().len(), 8040);
    }
}
