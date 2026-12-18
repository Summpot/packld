//! One Order-1 model for a group of independently addressable blocks.
use super::{
    Finder, INITIAL, LANES, ORDER1, Prices, Rans, Sequence, Stream, contexts, encoder, parse::Index,
};
use rayon::prelude::*;

pub(crate) struct Group {
    pub header: Vec<u8>,
    pub blocks: Vec<Vec<u8>>,
}

// Prefixes participate in match searches but never in symbol counts. Join
// them only while a worker is parsing, so a large image needs one copy of
// the shared dictionary plus scratch space proportional to the worker count.
pub(crate) struct Input<'a> {
    pub prefix: &'a [u8],
    pub bytes: &'a [u8],
}

impl Input<'_> {
    fn parse(
        &self,
        prefix: Option<&Index>,
        previous: Option<(&Prices, &[Sequence])>,
    ) -> Vec<Sequence> {
        if self.bytes.len() < 32 || self.bytes.iter().all(|&x| x == self.bytes[0]) {
            return Vec::new();
        }
        let input = [self.prefix, self.bytes].concat();
        let finder = Finder::new(&input, self.prefix.len(), prefix);
        match previous {
            Some((prices, path)) => finder.reparse(prices, path),
            None if finder.sparse() => vec![Sequence::literals(self.bytes.len())],
            None => finder.parse(),
        }
    }
}

pub(crate) struct Prefix<'a> {
    pub bytes: &'a [u8],
    index: Index,
}

impl<'a> Prefix<'a> {
    pub fn new(bytes: &'a [u8], chunk: usize) -> Self {
        Self {
            bytes,
            index: Index::prefix(bytes, chunk),
        }
    }

    pub(super) fn get(&self, bytes: &[u8]) -> Option<&Index> {
        std::ptr::eq(bytes, self.bytes).then_some(&self.index)
    }

    // A first parse gives a cheap estimate in bits without training
    // tables or reparsing. Charge seven bits per literal, a length pair,
    // and the significant bits of each match distance.
    fn estimate(&self, bytes: &[u8]) -> usize {
        let path = Input {
            prefix: self.bytes,
            bytes,
        }
        .parse(Some(&self.index), None);
        path.iter()
            .map(|s| 7 * s.literals as usize + 7 + s.distance.ilog2() as usize)
            .sum()
    }

    pub fn worthwhile(&self, plain: &Self, cold: &[&[u8]], dict: &[u8]) -> bool {
        let samples = cold.len().min(8);
        let (before, after) = (0..samples)
            .into_par_iter()
            .map(|i| {
                let b = cold[(2 * i + 1) * cold.len() / (2 * samples)];
                (plain.estimate(b), self.estimate(b))
            })
            .reduce(|| (0, 0), |(a, b), (c, d)| (a + c, b + d));
        let cost = plain.estimate(dict).min(dict.len() * 8) + 8 * 40;
        before.saturating_sub(after) * cold.len() > cost * samples
    }
}

pub(crate) fn encode(data: &[Input<'_>], history: &Prefix<'_>) -> Group {
    let _timer = encoder::SHARED_PLAN.time();
    let prefix = |b: &Input<'_>| history.get(b.prefix);
    let mut paths: Vec<_> = data.par_iter().map(|b| b.parse(prefix(b), None)).collect();
    if paths.iter().filter(|p| !p.is_empty()).count() < 2 {
        return Group {
            header: Vec::new(),
            blocks: vec![Vec::new(); data.len()],
        };
    }
    // Reprice each chunk once from the pooled frequencies, then retrain
    // the common model on the resulting paths in input order.
    for pass in 0..=1 {
        let mut all = Stream::default();
        let mut codes = Vec::new();
        let parts: Vec<_> = data
            .par_iter()
            .zip(&paths)
            .map(|(input, path)| {
                let mut part = Stream {
                    start: input.prefix.len(),
                    ..Stream::default()
                };
                if path.is_empty() {
                    return (part, Vec::new());
                }
                let bytes = [input.prefix, input.bytes].concat();
                let seq = part.record(&bytes, path);
                (part, seq)
            })
            .collect();
        // Indexed collect preserves the stream order that cluster samples.
        for (part, seq) in &parts {
            all.literals.extend_from_slice(&part.literals);
            all.contexts.extend_from_slice(&part.contexts);
            all.align.extend_from_slice(&part.align);
            all.first.extend_from_slice(&part.first);
            codes.extend_from_slice(seq);
        }
        let mut rans = Rans::new([INITIAL; LANES]);
        let ll = contexts::cluster(
            &all.first,
            &codes.iter().map(|c| c[0]).collect::<Vec<_>>(),
            4,
        );
        let group = contexts::cluster(&all.contexts, &all.literals, 16);
        let map = std::array::from_fn(|i| group[i] | ll[i] << 4);
        let (tables, models) = all.train_order1(&mut rans, &codes, &map);
        if pass == 1 {
            let blocks = parts
                .into_par_iter()
                .zip(&paths)
                .map(|((part, seq), path)| {
                    if path.is_empty() {
                        return Vec::new();
                    }
                    let _timer = encoder::RANS_EMIT.time();
                    let mut lit = Rans::new([INITIAL; LANES]);
                    part.emit_order1(&mut lit, &seq, path, &map, &tables, &models);
                    part.finish(ORDER1, seq.len(), &[], Rans::new([INITIAL; LANES]), lit)
                })
                .collect();
            return Group {
                header: rans.header,
                blocks,
            };
        }
        paths = data
            .par_iter()
            .zip(paths)
            .map(|(input, path)| {
                if path.len() <= 1 {
                    return path;
                }
                let prices = Prices::new(&tables, &models, ORDER1, &path, map);
                input.parse(prefix(input), Some((&prices, &path)))
            })
            .collect();
    }
    unreachable!()
}

// Repeated bytes in one chunk are cheap local matches. Rank spans by
// coverage across chunks instead. Hash collisions and the folded mask
// only affect ranking. The dictionary always contains actual input bytes.
pub(crate) fn train(chunks: &[&[u8]], limit: usize) -> Vec<u8> {
    let _timer = encoder::DICT_TRAIN.time();
    const STEP: usize = 256;
    const WINDOW: usize = 8;
    let size = chunks.iter().map(|b| b.len()).sum::<usize>();
    let capacity = limit.min(size / 16) / STEP;
    if capacity == 0 || chunks.len() < 2 {
        return Vec::new();
    }
    let bits = size.next_power_of_two().ilog2().min(21);
    let mut masks = vec![0u64; 1 << bits];
    let hash = |s: &[u8]| {
        (u64::from_le_bytes(s.try_into().unwrap()).wrapping_mul(0x9e37_79b9_7f4a_7c15)
            >> (64 - bits)) as usize
    };
    for (i, b) in chunks.iter().enumerate() {
        for w in b.windows(WINDOW) {
            masks[hash(w)] |= 1 << (i % 64);
        }
    }
    // Each window's contribution is fixed until covered. Compact the
    // masks once so rescoring spans needs only a byte lookup per window.
    let mut weights: Vec<_> = masks
        .into_iter()
        .map(|m| m.count_ones().saturating_sub(1) as u8)
        .collect();
    let score = |weights: &[u8], src: &[u8]| -> u32 {
        src.windows(WINDOW)
            .map(|s| u32::from(weights[hash(s)]))
            .sum()
    };
    // Source coordinates break ties independently of worker order.
    let mut best: std::collections::BinaryHeap<_> = chunks
        .par_iter()
        .enumerate()
        .flat_map_iter(|(i, b)| {
            b.as_chunks::<STEP>()
                .0
                .iter()
                .enumerate()
                .map(move |(j, s)| (i, j * STEP, s))
        })
        .filter_map(|(i, j, s)| {
            let value = score(&weights, s);
            (value > 0 && !s.iter().all(|&x| x == s[0])).then_some((value, i, j))
        })
        .collect();
    // Removing covered windows can only lower the remaining scores.
    // Recompute a stale upper bound when it reaches the top of the heap.
    let mut selected = vec![];
    while let Some((old, i, j)) = best.pop() {
        let s = &chunks[i][j..j + STEP];
        let value = score(&weights, s);
        if value == 0 {
            continue;
        }
        if value < old {
            best.push((value, i, j));
            continue;
        }
        for w in s.windows(WINDOW) {
            weights[hash(w)] = 0;
        }
        selected.push((i, j));
        if selected.len() == capacity {
            break;
        }
    }
    // Keep adjacent spans together for longer matches and a smaller
    // compressed dictionary.
    selected.sort_unstable();
    selected
        .into_iter()
        .flat_map(|(i, j)| chunks[i][j..j + STEP].iter().copied())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plz_shared_tables_decode_chunks_in_any_order() {
        let entry = (0..8192)
            .map(|i| (i * 31 + (i >> 7)) as u8)
            .collect::<Vec<_>>();
        let mut cold = entry.clone();
        cold.reverse();
        let other = [&cold[137..], &entry[..1200]].concat();
        let dict = train(&[&cold, &other], 32768);
        assert!(!dict.is_empty());
        let history = [&entry[..], &dict].concat();
        let inputs = [
            Input {
                prefix: &[],
                bytes: &entry,
            },
            Input {
                prefix: &entry,
                bytes: &dict,
            },
            Input {
                prefix: &history,
                bytes: &cold,
            },
            Input {
                prefix: &history,
                bytes: &other,
            },
        ];
        let group = encode(&inputs, &Prefix::new(&history, cold.len()));
        assert!(!group.header.is_empty());
        for i in [3, 1, 0, 2] {
            let mut encoded = group.blocks[i].clone();
            encoded.splice(12..12, group.header.iter().copied());
            let Input { prefix, bytes } = inputs[i];
            let out = super::super::reference::decode_with_history(&encoded, bytes.len(), prefix)
                .unwrap();
            assert_eq!(out, bytes);
        }
    }
}
