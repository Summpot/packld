//! PLZ v5 uses four rANS lanes for literals, lengths and distances.
//! See plz.md for the wire format and runtime/plz.c for the decoder.

#[path = "plz/contexts.rs"]
mod contexts;
#[path = "plz/encoder.rs"]
pub(crate) mod encoder;
#[path = "plz/parse.rs"]
mod parse;
#[path = "plz/phrases.rs"]
mod phrases;
#[path = "plz/shared.rs"]
pub(crate) mod shared;

use parse::{Finder, Prices, Sequence};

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
const ORDER1: u8 = 0x55;
const ORDER_BITS: u32 = 4;
const ALIGN_LOG: u32 = 6;
const ALIGNED: usize = 11;
const RECENT: [usize; 4] = [1, 4, 8, 16];

fn previous_byte(input: &[u8], pos: usize) -> u8 {
    if pos == 0 { 0 } else { input[pos - 1] }
}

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

// The first four tables code literal lengths. Only inline streams
// condition the run length on the preceding output byte.
type Models = Vec<Table>;

fn distance_table([l, m, _]: SequenceCode) -> usize {
    5 + 2 * usize::from(m < 2) + usize::from(l == 0)
}

impl Rans {
    fn sequences(&mut self, sequences: &[SequenceCode], align: &[u8], runs: &[u8]) -> Models {
        let mut counts = vec![[0; 256]; 10];
        for (i, &item) in sequences.iter().enumerate() {
            let [l, m, d] = item;
            let row = runs.get(i).copied().unwrap_or(0);
            counts[row as usize][l as usize] += 1;
            if l < phrases::FIRST {
                counts[4][m as usize] += 1;
                counts[distance_table(item)][d as usize] += 1;
            }
        }
        for &low in align {
            counts[9][low as usize] += 1;
        }
        counts
            .into_iter()
            .enumerate()
            .map(|(i, c)| self.counted_table(c, if i == 9 { ALIGN_LOG } else { SEQUENCE_LOG }))
            .collect()
    }

    fn sequence(&mut self, item: SequenceCode, tables: &[Table], align: &mut &[u8], run: usize) {
        if item[0] < phrases::FIRST {
            if item[2] as usize >= ALIGNED {
                self.emit(
                    1,
                    ALIGN_LOG,
                    tables[9][*align.split_off_last().unwrap() as usize],
                );
            }
            self.emit(
                2,
                SEQUENCE_LOG,
                tables[distance_table(item)][item[2] as usize],
            );
            self.emit(1, SEQUENCE_LOG, tables[4][item[1] as usize]);
        }
        self.emit(0, SEQUENCE_LOG, tables[run][item[0] as usize]);
    }

    fn staged(sequences: &[SequenceCode], mut align: &[u8]) -> (Self, Models) {
        let mut seq = Self::new([INITIAL; LANES]);
        let tables = seq.sequences(sequences, align, &[]);
        for &item in sequences.iter().rev() {
            seq.sequence(item, &tables, &mut align, 0);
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
    start: usize,
    first: Vec<u8>,
    contexts: Vec<u8>,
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

    // The primary rows have 256 slots. Folding rare bytes into a shared
    // escape distribution leaves enough slots for the common symbols.
    fn train_order1(
        &self,
        rans: &mut Rans,
        sequences: &[SequenceCode],
        map: &[u8; 256],
    ) -> (Models, Models) {
        self.order1_models(rans, sequences, map, false)
    }

    fn order1_models(
        &self,
        rans: &mut Rans,
        sequences: &[SequenceCode],
        map: &[u8; 256],
        dense: bool,
    ) -> (Models, Models) {
        rans.header.extend_from_slice(map);
        let runs: Vec<_> = self.first.iter().map(|&p| map[p as usize] >> 4).collect();
        let tables = rans.sequences(sequences, &self.align, &runs);
        let mut counts = vec![[0u32; 256]; 1 << ORDER_BITS];
        for (&ctx, &b) in self.contexts.iter().zip(&self.literals) {
            counts[(map[ctx as usize] & 15) as usize][b as usize] += 1;
        }
        let mut escaped = [0; 256];
        let mut models = Vec::new();
        for mut row in counts {
            let total = row.iter().sum::<u32>();
            escaped[255] += row[255];
            for b in 0..255 {
                // A short stream has fewer chances to repay a row entry.
                // Large streams retain symbols worth half a slot or more.
                let rare = if dense {
                    // A quarter slot and two occurrences buy fewer serial escapes.
                    u64::from(row[b]) * 1024 < u64::from(total) || row[b] < 2
                } else if self.literals.len() < 32768 {
                    row[b] * 160 < total || row[b] < 8
                } else {
                    u64::from(row[b]) * 512 < u64::from(total) || row[b] < 3
                };
                if rare {
                    escaped[b] += row[b];
                    row[255] += row[b];
                    row[b] = 0;
                }
            }
            models.push(rans.counted_table(row, 8));
        }
        models.push(rans.counted_table(escaped, LITERAL_LOG));
        (tables, models)
    }

    fn emit_order1(
        &self,
        rans: &mut Rans,
        sequences: &[SequenceCode],
        parsed: &[Sequence],
        map: &[u8; 256],
        tables: &[Table],
        models: &[Table],
    ) -> usize {
        let mut escapes = 0;
        let mut end = self.literals.len();
        let mut align = self.align.as_slice();
        for (i, (item, &codes)) in parsed.iter().zip(sequences).enumerate().rev() {
            for _ in 0..item.literals {
                end -= 1;
                let row = &models[(map[self.contexts[end] as usize] & 15) as usize];
                let b = self.literals[end] as usize;
                if b == 255 || row[b].1 == 0 {
                    escapes += 1;
                    rans.emit(3, LITERAL_LOG, models.last().unwrap()[b]);
                    rans.emit(3, 8, row[255]);
                } else {
                    rans.emit(3, 8, row[b]);
                }
            }
            let run = map[self.first[i] as usize] >> 4;
            rans.sequence(codes, tables, &mut align, run as usize);
        }
        debug_assert!(align.is_empty() && end == 0);
        escapes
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
        let mut pos = self.start;
        let sequences = parsed
            .iter()
            .map(|item| {
                self.first.push(previous_byte(input, pos));
                let l = item.literals as usize;
                let m = item.match_value();
                self.literals.extend_from_slice(&input[pos..pos + l]);
                for i in pos..pos + l {
                    self.contexts.push(previous_byte(input, i));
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
        let (mut seq, mut tables) = Rans::staged(&sequences, &self.align);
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
            let work =
                sequence_work + literal_work(kind, n, 0, seq.header.len() + lit.header.len());
            candidates.add(fixed + size, work, || {
                self.finish(kind, tokens, &dict, &seq, lit)
            });
        }
        // Price the next parse from the smallest model. A speed preference
        // must not suppress a competitive learned map or change its prices.
        let mut smallest = baseline;
        let mut map = [0; 256];
        if n >= 1024 && dict.is_empty() {
            // Both maps index the actual predecessor, including the last
            // byte of a match. Compare high bits with learned groups using
            // the complete header and refill stream of each candidate.
            let high_bits = std::array::from_fn(|p| (p as u8) >> (8 - ORDER_BITS));
            let mut compare = |trial_map: [u8; 256], dense| {
                let mut order = Rans::new([INITIAL; LANES]);
                let (seq_models, models) =
                    self.order1_models(&mut order, &sequences, &trial_map, dense);
                let escapes = self.emit_order1(
                    &mut order,
                    &sequences,
                    parsed,
                    &trial_map,
                    &seq_models,
                    &models,
                );
                let size = order.size();
                if size < smallest {
                    smallest = size;
                    mode = ORDER1;
                    map = trial_map;
                    tables = seq_models;
                    byte_tables = models;
                }
                let work =
                    sequence_work + literal_work(ORDER1, n, escapes, order.header.len() - 256);
                candidates.add(fixed + size, work, || {
                    self.finish(ORDER1, tokens, &[], Rans::new(order.states), order)
                });
                (size, escapes)
            };
            // A fixed row trial includes the map and escape-table costs.
            // Give learned rows 3% headroom to recover a small deficit.
            let combine =
                |group: [u8; 256], ll: [u8; 256]| std::array::from_fn(|p| group[p] | (ll[p] << 4));
            let (size, _) = compare(high_bits, false);
            if size <= baseline + baseline / 32 {
                let runs: Vec<_> = sequences.iter().map(|s| s[0]).collect();
                let ll = contexts::cluster(&self.first, &runs, 4);
                let learned = combine(
                    contexts::cluster(&self.contexts, &self.literals, 1 << ORDER_BITS),
                    ll,
                );
                let (size, escapes) = compare(learned, false);
                // A denser primary table can remove dependent lookups
                // when staging would sacrifice too much space.
                if n >= 32768 && size < baseline && escapes * 32 >= n {
                    compare(learned, true);
                }
            }
        }
        estimate.then(|| Prices::new(&tables, &byte_tables, mode, parsed, map))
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

// Relative costs calibrated on 256 KiB Winc and Argus blocks with the
// x86-64 PE stub. SIMD staging costs about half as much per byte as the
// predecessor chain. An escape adds a branch and a dependent lookup.
// Table setup scales with both encoded frequencies and expanded slots.
// The ten sequence tables have the same slot count in every candidate.
fn literal_work(mode: u8, n: usize, escapes: usize, header: usize) -> usize {
    let (cost, slots) = match mode {
        ORDER1 => (4, 16 * 256 + 512),
        DELTA => (4, 512), // SIMD followed by scalar prediction
        POSITION | PREVIOUS => (2, 4 * 512),
        _ => (2, 512),
    };
    cost * n + 6 * escapes + 3 * header + slots / 2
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
        // aligned byte should pay for more than an escape.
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

pub(super) fn direct(encoded: &[u8]) -> bool {
    encoded[0] == REPEAT
        || (matches!(encoded[0], DIRECT | POSITION | PREVIOUS | ORDER1) && encoded[8] == 0)
}

// Compare actual stored costs before applying the decode preference.
// Short scans are cheap. A large asset can occupy the last busy worker
// long after the other blocks finish, so require a larger saving there.
fn refine(len: usize, before: usize, after: usize) -> bool {
    let gain = before - after;
    if len <= 64 * 1024 {
        gain * 100 >= before
    } else if len > 512 * 1024 {
        gain * 16 >= before
    } else {
        gain * 28 >= before
    }
}

// The finder can match the prefix, but neither parse emits it. Every
// independent chunk starts with the same recent-distance state.
pub(super) fn compress_with_history(input: &[u8], limit: usize, history: &[u8]) -> Vec<u8> {
    compress_indexed(input, limit, history, None)
}

pub(super) fn compress_indexed(
    input: &[u8],
    limit: usize,
    history: &[u8],
    prefix: Option<&shared::Prefix<'_>>,
) -> Vec<u8> {
    assert!(input.len() + history.len() <= 1 << 20);
    if input.len() <= 2 {
        return input.to_vec();
    }
    if input.iter().all(|&byte| byte == input[0]) {
        return vec![REPEAT, input[0]];
    }
    if input.len() < 32 {
        return input.to_vec();
    }
    let stream = || Stream {
        start: history.len(),
        ..Stream::default()
    };
    let joined;
    let bytes = if history.is_empty() {
        input
    } else {
        joined = [history, input].concat();
        &joined
    };
    let finder = Finder::new(bytes, history.len(), prefix.and_then(|p| p.get(history)));
    let literals = [Sequence::literals(input.len())];
    let mut candidates = Candidates::default();
    if finder.sparse() {
        stream().encode(bytes, &literals, false, &mut candidates);
        return candidates.select();
    }
    let initial = finder.parse();
    let runs = initial.len();
    let mut prices = stream().encode(bytes, &initial, runs > 1, &mut candidates);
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
        stream().encode(bytes, &literals, false, &mut candidates);
        if candidates.smallest() * 16 < initial_size * 15 {
            return candidates.select();
        }
    }
    let size = candidates.smallest();
    if size > limit * 2 || (runs * 256 < input.len() && size >= input.len()) {
        return candidates.select();
    }
    // Freeze the model during each backwards pass. Reprice from the
    // actual serialized parse, including the new recent-distance history.
    let mut previous = initial;
    for pass in 1..=2 {
        let Some(model) = prices else { break };
        let parsed = finder.reparse(&model, &previous);
        if parsed == previous {
            break;
        }
        prices = stream().encode(bytes, &parsed, pass == 1, &mut candidates);
        if pass == 1 && !refine(input.len(), size, candidates.smallest()) {
            break;
        }
        previous = parsed;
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
    for (len, minimum_gain) in [(32768, 28), (262144, 100), (1048576, 175)] {
        assert!(!refine(len, 2800, 2800));
        assert!(!refine(len, 2800, 2801 - minimum_gain));
        assert!(refine(len, 2800, 2800 - minimum_gain));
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

#[cfg(test)]
#[test]
fn plz_random_access_history_is_not_emitted() {
    let mut seed = 57u32;
    let bytes: Vec<_> = (0..32768)
        .map(|_| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 24) as u8
        })
        .collect();
    for len in [31, 4097, 32768] {
        let history = &bytes[..len];
        let mut input = history.repeat(32768usize.div_ceil(len));
        input.truncate(32768);
        for n in [32768, 737] {
            let enc = compress_with_history(&input[..n], n, history);
            assert!(enc.len() < 100);
            assert!(try_decompress(&enc, n).is_none());
            assert_eq!(
                reference::decode_with_history(&enc, n, history).unwrap(),
                input[..n]
            );
        }
    }
}
