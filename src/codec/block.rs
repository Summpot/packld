//! Shared 8-byte block header and size comparison for data and code.
//! Bit 31 of the stored length selects the stream's inverse transform.
//! Literal blocks are always unfiltered.
use crate::config::Codec;
use anyhow::Result;
use std::borrow::Cow;

const FILTERED: u32 = 1 << 31;
pub(crate) type Filter = fn(&mut [u8]) -> bool;

pub(crate) struct Block<'a> {
    data: Cow<'a, [u8]>,
    raw: usize,
    pub saved: usize,
}

impl Block<'_> {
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

impl Codec {
    pub(crate) fn encode_block(self, input: &[u8], filter: Option<Filter>) -> Result<Block<'_>> {
        let raw = input.len();
        debug_assert!(raw < FILTERED as usize);
        let plain = self.compress(input)?;
        let size = plain.len().min(raw).next_multiple_of(8);
        if let Some(transform) = filter
            && size > 8
        {
            let mut buf = input.to_vec();
            if transform(&mut buf) {
                let filtered = self.compress(&buf)?;
                let span = filtered.len().next_multiple_of(8);
                if span < size {
                    return Ok(Block {
                        data: Cow::Owned(filtered),
                        raw,
                        saved: size - span,
                    });
                }
            }
        }
        let data = if plain.len() < raw {
            Cow::Owned(plain)
        } else {
            Cow::Borrowed(input)
        };
        Ok(Block {
            data,
            raw,
            saved: 0,
        })
    }
}

// Independent 1 KiB tiles bound the inverse's stack use. Gather the four
// little-endian byte columns of successive u32 differences. Every tile
// resets the predictor and the partial final tile stays unchanged.
pub(super) fn delta_shuffle(bytes: &mut [u8]) -> bool {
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
    bytes.len() >= 1024
}
