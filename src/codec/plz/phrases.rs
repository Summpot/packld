//! A frequent run of short sequence codes can share one rANS symbol.
//! The symbol points directly into the dictionary, so the decoder needs
//! neither a prefix tree nor space for an expanded instruction stream.
use super::{SequenceCode, log_cost};

pub(super) const FIRST: u8 = 33;
const WORDS: usize = 256 - FIRST as usize;
const SINGLES: usize = 128;
const MERGES: usize = 112;
const SYMBOLS: usize = SINGLES + MERGES;
const OTHER: u8 = u8::MAX;

fn word([l, m, d]: SequenceCode) -> Option<u16> {
    (l < 16 && m < 64 && d < 11).then(|| u16::from(l) | (u16::from(m) << 4) | (u16::from(d) << 10))
}

pub(super) struct Phrases {
    pub dict: Vec<u16>,
    pub codes: Vec<SequenceCode>,
}

struct Grammar {
    entries: Vec<Vec<u16>>,
    stream: Vec<u8>,
    links: Vec<u32>,
    pairs: Vec<usize>,
}

impl Grammar {
    fn new(source: &[SequenceCode]) -> Self {
        let mut counts = vec![0u32; 11 << 10];
        let mut unique = Vec::new();
        for t in source.iter().copied().filter_map(word) {
            let n = &mut counts[t as usize];
            if *n == 0 {
                unique.push(t);
            }
            *n += 1;
        }
        unique.retain(|&t| counts[t as usize] >= 4);
        unique.sort_unstable_by_key(|&t| (std::cmp::Reverse(counts[t as usize]), t));
        unique.truncate(SINGLES);
        counts.fill(OTHER as u32);
        let mut entries = Vec::with_capacity(SYMBOLS);
        for t in unique {
            counts[t as usize] = entries.len() as u32;
            entries.push(vec![t]);
        }
        let stream = source
            .iter()
            .map(|&s| word(s).map_or(OTHER, |t| counts[t as usize] as u8))
            .collect();
        Self {
            entries,
            stream,
            links: vec![0; SYMBOLS * SYMBOLS],
            pairs: Vec::new(),
        }
    }

    // Prefer adjacent symbols whose joint probability exceeds the product
    // of their marginal probabilities. Only observed pairs need visiting.
    fn best_pair(&mut self, counts: &[u32; 256]) -> Option<(usize, usize)> {
        for w in self.stream.windows(2) {
            let [x, y] = [w[0], w[1]];
            if x == OTHER || y == OTHER {
                continue;
            }
            let key = x as usize * SYMBOLS + y as usize;
            if self.links[key] == 0 {
                self.pairs.push(key);
            }
            self.links[key] += 1;
        }
        let mut best = None;
        let mut highest = 0;
        let total = log_cost(self.stream.len() as u32);
        for key in self.pairs.drain(..) {
            let n = std::mem::take(&mut self.links[key]);
            let (x, y) = (key / SYMBOLS, key % SYMBOLS);
            if n < 8 || self.entries[x].len() + self.entries[y].len() > 24 {
                continue;
            }
            let score =
                n as i32 * (log_cost(n) + total - log_cost(counts[x]) - log_cost(counts[y]));
            if score > highest {
                highest = score;
                best = Some((x, y));
            }
        }
        best
    }

    fn merge(&mut self, x: usize, y: usize) {
        let mut entry = self.entries[x].clone();
        entry.extend_from_slice(&self.entries[y]);
        let mut write = 0;
        let mut read = 0;
        while read < self.stream.len() {
            if self.stream[read] == x as u8 && self.stream.get(read + 1) == Some(&(y as u8)) {
                self.stream[write] = self.entries.len() as u8;
                read += 2;
            } else {
                self.stream[write] = self.stream[read];
                read += 1;
            }
            write += 1;
        }
        self.stream.truncate(write);
        self.entries.push(entry);
    }

    fn materialize(&self, source: &[SequenceCode], counts: &[u32; 256]) -> Phrases {
        let mut sorted = (0..self.entries.len())
            .filter(|&i| counts[i] >= 4)
            .collect::<Vec<_>>();
        sorted.sort_unstable_by_key(|&i| {
            (
                std::cmp::Reverse(counts[i] as usize * self.entries[i].len()),
                i,
            )
        });
        let mut dict = Vec::new();
        let mut chosen = Vec::<usize>::new();
        let mut index = [0; 256];
        // Leave room for all 33 ordinary literal-length codes in the
        // 128-slot model, and spare slots for skewed distributions.
        for i in sorted.into_iter().take(64) {
            let entry = &self.entries[i];
            // The tag is a word offset, so a suffix can share the
            // terminator of a longer dictionary entry.
            if let Some(&j) = chosen.iter().find(|&&j| self.entries[j].ends_with(entry)) {
                index[i] = index[j] + (self.entries[j].len() - entry.len()) as u8;
                chosen.push(i);
                continue;
            }
            if dict.len() + entry.len() > WORDS {
                continue;
            }
            chosen.push(i);
            index[i] = FIRST + dict.len() as u8;
            dict.extend_from_slice(entry);
            *dict.last_mut().unwrap() |= 0x8000;
        }
        let mut codes = Vec::with_capacity(self.stream.len());
        let mut at = 0;
        for &id in &self.stream {
            let size = self.entries.get(id as usize).map_or(1, Vec::len);
            let k = index[id as usize];
            // Entries that did not fit can still reuse smaller phrases.
            if k == 0 && size > 1 {
                let mut tail = &self.entries[id as usize][..];
                while !tail.is_empty() {
                    let best = chosen
                        .iter()
                        .filter(|&&i| tail.starts_with(&self.entries[i]))
                        .max_by_key(|&&i| self.entries[i].len());
                    if let Some(&i) = best {
                        codes.push([index[i], 0, 0]);
                        tail = &tail[self.entries[i].len()..];
                    } else {
                        codes.push(source[at + size - tail.len()]);
                        tail = &tail[1..];
                    }
                }
            } else if k == 0 {
                codes.push(source[at]);
            } else {
                codes.push([k, 0, 0]);
            }
            at += size;
        }
        debug_assert_eq!(at, source.len());
        Phrases { dict, codes }
    }
}

pub(super) fn candidates(source: &[SequenceCode], mut offer: impl FnMut(Phrases)) {
    let mut grammar = Grammar::new(source);
    for pass in 0..=MERGES {
        let mut counts = [0u32; 256];
        for &id in &grammar.stream {
            counts[id as usize] += 1;
        }
        let pair = if pass == MERGES {
            None
        } else {
            grammar.best_pair(&counts)
        };
        if pair.is_none() || pass % 8 == 0 {
            offer(grammar.materialize(source, &counts));
        }
        let Some((x, y)) = pair else { break };
        grammar.merge(x, y);
    }
}
