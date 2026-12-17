//! One Order-1 model for a group of independently addressable blocks.
use super::{Finder, INITIAL, LANES, ORDER1, Prices, Rans, Sequence, Stream, contexts};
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
    fn parse(&self, previous: Option<(&Prices, &[Sequence])>) -> Vec<Sequence> {
        if self.bytes.len() < 32 || self.bytes.iter().all(|&x| x == self.bytes[0]) {
            return Vec::new();
        }
        let input = [self.prefix, self.bytes].concat();
        let finder = Finder::new(&input, self.prefix.len());
        match previous {
            Some((prices, path)) => finder.reparse(prices, path),
            None => finder.parse(),
        }
    }
}

pub(crate) fn encode(data: &[Input<'_>]) -> Group {
    let mut paths: Vec<_> = data.par_iter().map(|b| b.parse(None)).collect();
    if paths.iter().filter(|p| !p.is_empty()).count() < 2 {
        return Group {
            header: Vec::new(),
            blocks: vec![Vec::new(); data.len()],
        };
    }
    for pass in 0..=2 {
        let mut all = Stream::default();
        let mut codes = Vec::new();
        let parts: Vec<_> = data
            .iter()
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
                all.literals.extend_from_slice(&part.literals);
                all.contexts.extend_from_slice(&part.contexts);
                all.align.extend_from_slice(&part.align);
                all.first.extend_from_slice(&part.first);
                codes.extend_from_slice(&seq);
                (part, seq)
            })
            .collect();
        let mut rans = Rans::new([INITIAL; LANES]);
        let ll = contexts::cluster(
            &all.first,
            &codes.iter().map(|c| c[0]).collect::<Vec<_>>(),
            4,
        );
        let group = contexts::cluster(&all.contexts, &all.literals, 16);
        let map = std::array::from_fn(|i| group[i] | ll[i] << 4);
        let (tables, models) = all.train_order1(&mut rans, &codes, &map);
        if pass == 2 {
            let blocks = parts
                .into_par_iter()
                .zip(&paths)
                .map(|((part, seq), path)| {
                    if path.is_empty() {
                        return Vec::new();
                    }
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
            .zip(&paths)
            .map(|(input, path)| {
                if path.is_empty() {
                    return Vec::new();
                }
                let prices = Prices::new(&tables, &models, ORDER1, path, map);
                input.parse(Some((&prices, path)))
            })
            .collect();
    }
    unreachable!()
}

// Repeated bytes in one chunk are cheap local matches. Rank spans by
// coverage across chunks instead. Hash collisions and the folded mask
// only affect ranking. The dictionary always contains actual input bytes.
pub(crate) fn train(chunks: &[&[u8]], limit: usize) -> Vec<u8> {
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
    let score = |m: &[u64], src: &[u8]| -> u32 {
        src.windows(WINDOW)
            .map(|s| m[hash(s)].count_ones().saturating_sub(1))
            .sum()
    };
    let mut best = std::collections::BinaryHeap::new();
    for (i, b) in chunks.iter().enumerate() {
        for (j, s) in b.as_chunks::<STEP>().0.iter().enumerate() {
            let value = score(&masks, s);
            if value > 0 && !s.iter().all(|&x| x == s[0]) {
                best.push((value, i, j * STEP));
            }
        }
    }
    // Removing covered windows can only lower the remaining scores.
    // Recompute a stale upper bound when it reaches the top of the heap.
    let mut selected = vec![];
    while let Some((old, i, j)) = best.pop() {
        let s = &chunks[i][j..j + STEP];
        let value = score(&masks, s);
        if value == 0 {
            continue;
        }
        if value < old {
            best.push((value, i, j));
            continue;
        }
        for w in s.windows(WINDOW) {
            masks[hash(w)] = 0;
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
        let group = encode(&inputs);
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
