//! Shared 8-byte block header and size comparison for data and code.
//! Bit 31 of the stored length selects the stream's inverse transform.
//! Literal blocks are always unfiltered.
use super::{encoder, plz};
use std::borrow::Cow;

const FILTERED: u32 = 1 << 31;
pub(crate) type Filter = fn(&mut [u8]) -> bool;
pub(crate) type Split3 = fn(&[u8]) -> (Vec<u8>, Vec<u8>, Vec<u8>);

pub(crate) struct Block<'a> {
    data: Cow<'a, [u8]>,
    raw: usize,
    pub saved: usize,
}

impl<'a> Block<'a> {
    pub fn local(input: &'a [u8]) -> Self {
        let mut block = Self::literal(input);
        block.select(plz::compress(input, input.len()), false);
        block
    }

    pub fn try_filtered(&mut self, input: &[u8]) {
        let limit = self.span() - 8;
        let encoded = plz::compress(input, limit);
        self.select(encoded, true);
    }

    // The filtered bit is meaningful only for a compressed record.
    pub fn select(&mut self, encoded: Vec<u8>, filtered: bool) -> bool {
        let size = encoded.len().next_multiple_of(8);
        let current = self.span() - 8;
        if encoded.is_empty() || size >= current {
            return false;
        }
        self.saved = if filtered {
            self.saved + current - size
        } else {
            0
        };
        self.data = Cow::Owned(encoded);
        true
    }

    pub fn literal(input: &'a [u8]) -> Self {
        debug_assert!(input.len() < FILTERED as usize);
        Self {
            data: Cow::Borrowed(input),
            raw: input.len(),
            saved: 0,
        }
    }

    pub fn span(&self) -> usize {
        8 + self.data.len().next_multiple_of(8)
    }

    pub fn append_to(&self, out: &mut Vec<u8>) {
        let mut stored = self.data.len() as u32;
        if self.saved != 0 {
            debug_assert!(self.data.len() < self.raw);
            stored |= FILTERED;
        }
        out.extend_from_slice(&stored.to_le_bytes());
        out.extend_from_slice(&(self.raw as u32).to_le_bytes());
        out.extend_from_slice(&self.data);
        out.resize(out.len().next_multiple_of(8), 0);
    }
}

pub(super) fn encode_data(input: &[u8], shuffle: bool) -> Block<'_> {
    let mut local = Block::local(input);
    if shuffle && input.len() >= 4096 && local.span() > 16 && correlated(input) {
        let _timer = encoder::SHUFFLE_TRIAL.time();
        let mut buf = input.to_vec();
        delta_shuffle(&mut buf);
        local.try_filtered(&buf);
    }
    local
}

// Sample up to eight tiles. Equal delta bytes capture both small steps
// and progressions with large strides, even across wraparound.
fn correlated(input: &[u8]) -> bool {
    let tiles = input.as_chunks::<1024>().0;
    let mut same = 0;
    let mut total = 0;
    for tile in tiles.iter().step_by(tiles.len().div_ceil(8).max(1)) {
        let mut previous = 0u32;
        let mut last = 0u32;
        for word in tile.as_chunks::<4>().0 {
            let value = u32::from_le_bytes(*word);
            let delta = value.wrapping_sub(previous);
            same += (delta ^ last)
                .to_le_bytes()
                .iter()
                .filter(|&&b| b == 0)
                .count();
            total += 4;
            previous = value;
            last = delta;
        }
    }
    same * 16 > total
}

pub(crate) fn encode_block(input: &[u8], filter: Option<Filter>) -> Block<'_> {
    let Some(transform) = filter else {
        return Block::local(input);
    };
    let timer = encoder::BCJ_TRIAL.time();
    let mut buf = input.to_vec();
    if !transform(&mut buf) {
        drop(timer);
        return Block::local(input);
    }
    let encoded = plz::compress(&buf, input.len());
    drop(timer);
    // Sparse edits and extreme ratios include already repetitive code
    // where normalization can destroy cheap matches. Count only enough
    // changed bytes to cross the density threshold.
    let threshold = input.len().div_ceil(256).max(8);
    let compare = encoded.len() * 8 < input.len()
        || encoded.len() * 8 > input.len() * 7
        || input
            .iter()
            .zip(&buf)
            .filter(|(a, b)| a != b)
            .take(threshold)
            .count()
            < threshold;
    let mut block = if compare {
        Block::local(input)
    } else {
        Block::literal(input)
    };
    block.select(encoded, true);
    block
}

pub(crate) fn encode_split3<'a>(input: &'a [u8], split: Split3) -> Block<'a> {
    let timer = encoder::BCJ_TRIAL.time();
    let (main, targets, disps) = split(input);
    if targets.is_empty() && disps.is_empty() {
        drop(timer);
        return Block::local(input);
    }
    debug_assert_eq!(main.len() + targets.len() + disps.len(), input.len());
    let pack_sub = |sub: &[u8]| -> Vec<u8> {
        if sub.is_empty() {
            return Vec::new();
        }
        let encoded = plz::compress(sub, sub.len());
        if !encoded.is_empty() && encoded.len() < sub.len() {
            encoded
        } else {
            sub.to_vec()
        }
    };
    let m = pack_sub(&main);
    let t = pack_sub(&targets);
    let d = pack_sub(&disps);
    let mut combined = Vec::with_capacity(24 + m.len() + t.len() + d.len());
    for word in [
        main.len() as u32,
        m.len() as u32,
        targets.len() as u32,
        t.len() as u32,
        disps.len() as u32,
        d.len() as u32,
    ] {
        combined.extend_from_slice(&word.to_le_bytes());
    }
    combined.extend_from_slice(&m);
    combined.extend_from_slice(&t);
    combined.extend_from_slice(&d);
    drop(timer);
    // Skip the redundant plain compression pass on normal code blocks where
    // stream separation extracted a healthy share of targets/displacements.
    let extracted = targets.len() + disps.len();
    let compare = input.len() < 4096
        || combined.len() * 8 < input.len()
        || combined.len() * 8 > input.len() * 7
        || m.len() * 8 < main.len()
        || extracted * 32 < input.len()
        || extracted * 2 > input.len();
    let mut block = if compare {
        Block::local(input)
    } else {
        Block::literal(input)
    };
    block.select(combined, true);
    block
}

// Independent 1 KiB tiles bound the inverse's stack use. Gather the four
// little-endian byte columns of successive u32 differences. Every tile
// resets the predictor and the partial final tile stays unchanged.
fn delta_shuffle(bytes: &mut [u8]) {
    for tile in bytes.as_chunks_mut::<1024>().0 {
        let original = *tile;
        let mut prev = 0u32;
        for (i, &word) in original.as_chunks::<4>().0.iter().enumerate() {
            let value = u32::from_le_bytes(word);
            let delta = value.wrapping_sub(prev);
            prev = value;
            for (column, b) in delta.to_le_bytes().into_iter().enumerate() {
                tile[column * 256 + i] = b;
            }
        }
    }
}

#[cfg(test)]
#[test]
fn shuffle_sample_distinguishes_large_strides_from_noise() {
    let mut bytes: Vec<_> = (0..4096u32)
        .flat_map(|i| i.wrapping_mul(0x9e37_79b9).to_le_bytes())
        .collect();
    assert!(correlated(&bytes));
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    for chunk in bytes.chunks_mut(8) {
        state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^= z >> 31;
        chunk.copy_from_slice(&z.to_le_bytes()[..chunk.len()]);
    }
    assert!(!correlated(&bytes));
}
