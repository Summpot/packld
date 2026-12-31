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

// Compare the actual padded sizes. Apparent branch operands can be
// embedded data, so keep the unfiltered encoding on ties.
fn trial<'a>(
    pool: &encoder::Pool,
    input: &'a [u8],
    filtered: impl FnOnce() -> Vec<u8> + Send,
) -> Block<'a> {
    let (mut block, encoded) = pool.join(
        || Block::local(input),
        || {
            let _timer = encoder::BCJ_TRIAL.time();
            filtered()
        },
    );
    block.select(encoded, true);
    block
}

pub(crate) fn encode_block<'a>(
    pool: &encoder::Pool,
    input: &'a [u8],
    filter: Option<Filter>,
) -> Block<'a> {
    let Some(transform) = filter else {
        return Block::local(input);
    };
    trial(pool, input, || {
        let mut buf = input.to_vec();
        if transform(&mut buf) {
            plz::compress(&buf, input.len())
        } else {
            Vec::new()
        }
    })
}

pub(crate) fn encode_split3<'a>(pool: &encoder::Pool, input: &'a [u8], split: Split3) -> Block<'a> {
    trial(pool, input, || pack_split3(pool, input, split))
}

fn pack_split3(pool: &encoder::Pool, input: &[u8], split: Split3) -> Vec<u8> {
    let (main, targets, disps) = split(input);
    if targets.is_empty() && disps.is_empty() {
        return Vec::new();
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
    let (m, (t, d)) = pool.join(
        || pack_sub(&main),
        || pool.join(|| pack_sub(&targets), || pack_sub(&disps)),
    );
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
    combined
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
