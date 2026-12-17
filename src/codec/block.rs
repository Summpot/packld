//! Shared 8-byte block header and size comparison for data and code.
//! Bit 31 of the stored length selects the stream's inverse transform.
//! Literal blocks are always unfiltered.
use std::borrow::Cow;

const FILTERED: u32 = 1 << 31;
pub(crate) type Filter = fn(&mut [u8]) -> bool;

pub(crate) struct Block<'a> {
    data: Cow<'a, [u8]>,
    raw: usize,
    pub saved: usize,
}

impl<'a> Block<'a> {
    pub fn local(input: &'a [u8], history: &[u8]) -> Self {
        let raw = input.len();
        debug_assert!(raw < FILTERED as usize);
        let plain = super::plz::compress_with_history(input, raw, history);
        let data = if plain.len().next_multiple_of(8) < raw.next_multiple_of(8) {
            Cow::Owned(plain)
        } else {
            Cow::Borrowed(input)
        };
        Self {
            data,
            raw,
            saved: 0,
        }
    }

    pub fn try_filtered(&mut self, input: &[u8], history: &[u8]) {
        let limit = self.span() - 8;
        let encoded = super::plz::compress_with_history(input, limit, history);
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
        Self {
            data: Cow::Borrowed(input),
            raw: input.len(),
            saved: 0,
        }
    }

    pub fn plz_direct(&self) -> bool {
        self.data.len() == self.raw || super::plz::direct(&self.data)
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

pub(crate) fn encode_block(input: &[u8], filter: Option<Filter>) -> Block<'_> {
    encode_with_history(input, filter, &[])
}

pub(crate) fn encode_with_history<'a>(
    input: &'a [u8],
    filter: Option<Filter>,
    history: &[u8],
) -> Block<'a> {
    let mut local = Block::local(input, history);
    if let Some(transform) = filter
        && local.span() > 16
    {
        let mut buf = input.to_vec();
        if transform(&mut buf) {
            local.try_filtered(&buf, history);
        }
    }
    local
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
