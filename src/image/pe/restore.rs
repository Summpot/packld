use super::{
    PAGE_SIZE, Section, align_up, blocks, loader::NativeRanges, overlaps, put_u32, u16_le, u32_le,
};
use crate::{codec::encoder, config::Bcj, image::RestoreSection, pack::Target};
use anyhow::Result;
use object::pe::*;

const RX: u32 = 0x20;
const R: u32 = 2;
const RW: u32 = 4;
const PDATA_DELTA: u32 = 1;

pub(super) struct Plan {
    pub payload: Vec<u8>,
    pub descriptors: Vec<RestoreSection>,
    decode_jobs: usize,
    target: Target,
    file_align: usize,
}

impl Plan {
    pub fn new(
        text: Section,
        prefix: usize,
        code: blocks::Payload,
        target: Target,
        decode_jobs: usize,
        file_align: usize,
    ) -> Self {
        Self {
            descriptors: vec![RestoreSection {
                target_rva: text.virtual_addr as u32,
                native_prefix: prefix as u32,
                raw_size: (text.virtual_size.min(text.raw_size) - prefix) as u32,
                map_size: align_up(text.virtual_size, PAGE_SIZE) as u32,
                payload_off: 0,
                payload_size: code.bytes.len() as u32,
                final_protect: RX,
                filter_kind: 0,
            }],
            payload: code.bytes,
            decode_jobs,
            target,
            file_align,
        }
    }

    // Each removed run is the suffix of one PE section. Splitting at the
    // next native page preserves all original addresses, including pointers
    // inside TLS, LoadConfig, debug records and the import lookup tables.
    // Within read-only sections, the retained prefix is trimmed down to
    // file_align past the last loader byte so the rest of that page can
    // still be compressed and restored in place.
    pub fn data_sections(
        &mut self,
        pool: &encoder::Pool,
        bytes: &[u8],
        sections: &[Section],
        native: &NativeRanges,
        reloc_table: Option<&[u8]>,
        exception: (usize, usize),
    ) -> Result<Vec<Section>> {
        let alignment = self.file_align;
        let mut output = Vec::new();
        for &s in sections {
            let flags = s.chars
                & (IMAGE_SCN_MEM_READ
                    | IMAGE_SCN_MEM_WRITE
                    | IMAGE_SCN_MEM_EXECUTE
                    | IMAGE_SCN_MEM_DISCARDABLE
                    | IMAGE_SCN_MEM_SHARED);
            let size = s.raw_size.min(s.virtual_size);
            let (protect, filter) = match &s.name {
                b".rdata\0\0" if flags == IMAGE_SCN_MEM_READ => (R, 0),
                b".data\0\0\0" if flags == IMAGE_SCN_MEM_READ | IMAGE_SCN_MEM_WRITE => (RW, 0),
                // ARM64 RUNTIME_FUNCTION uses a different two-word layout.
                b".pdata\0\0"
                    if flags == IMAGE_SCN_MEM_READ
                        && !self.target.arm()
                        && exception == (s.virtual_addr, size)
                        && size.is_multiple_of(12) =>
                {
                    (R, PDATA_DELTA)
                }
                _ => {
                    output.push(s);
                    continue;
                }
            };
            let mut remaining = s;
            let base = s.virtual_addr;
            let end = base + size;
            let mut start = base;
            for range in native.pages.iter().chain(std::iter::once(&(end..end))) {
                if range.end <= start {
                    continue;
                }
                let stop = range.start.min(end);
                let page_prefix = start - remaining.virtual_addr;
                let prefix = if protect == R && filter == 0 && page_prefix > 0 && alignment > 0 {
                    let last_native = native
                        .exact
                        .iter()
                        .filter(|r| r.start < start && r.end > remaining.virtual_addr)
                        .map(|r| r.end.min(start))
                        .max()
                        .unwrap_or(remaining.virtual_addr);
                    let trimmed =
                        align_up(last_native - remaining.virtual_addr, alignment).min(page_prefix);
                    clamp_prefix_for_relocs(
                        reloc_table,
                        remaining.virtual_addr,
                        trimmed,
                        page_prefix,
                        alignment,
                    )
                } else {
                    page_prefix
                };
                let raw = stop.saturating_sub(remaining.virtual_addr + prefix);
                let eligible = if filter == PDATA_DELTA {
                    start == base && stop == end && raw != 0
                } else {
                    raw >= PAGE_SIZE && (protect != RW || stop == end)
                };
                if eligible {
                    let pos = s.raw_ptr + (remaining.virtual_addr + prefix - base);
                    let original = &bytes[pos..pos + raw];
                    let mut deltas;
                    let input = if filter == PDATA_DELTA {
                        deltas = original.to_vec();
                        pdata_delta(&mut deltas);
                        &deltas[..]
                    } else {
                        original
                    };
                    let compressed =
                        blocks::compress(pool, input, self.target, Bcj::Off, self.decode_jobs);
                    let last = stop == end;
                    let removed = if last {
                        remaining.raw_size - prefix
                    } else {
                        raw
                    };
                    // Each initialized data pointer can add a replay gap.
                    // Allow one byte per slot, one extra per 128 bytes of
                    // gaps and up to five bytes for the initial RVA.
                    let mut overhead = 32 + alignment + if last { 0 } else { 40 };
                    if protect == RW {
                        overhead += raw / 8 + raw / 128 + 5;
                    }
                    if filter == PDATA_DELTA || removed > compressed.bytes.len() + overhead {
                        let extent = if last {
                            remaining.virtual_size
                        } else {
                            prefix + raw
                        };
                        self.descriptors.push(RestoreSection {
                            target_rva: remaining.virtual_addr as u32,
                            native_prefix: prefix as u32,
                            raw_size: raw as u32,
                            map_size: align_up(extent, PAGE_SIZE) as u32,
                            payload_off: self.payload.len().try_into()?,
                            payload_size: compressed.bytes.len().try_into()?,
                            final_protect: protect,
                            filter_kind: filter,
                        });
                        self.payload.extend_from_slice(&compressed.bytes);
                        output.push(Section {
                            virtual_size: extent,
                            raw_size: prefix,
                            ..remaining
                        });
                        if last {
                            remaining.virtual_size = 0;
                            break;
                        }
                        remaining = Section {
                            name: *b".pkro\0\0\0",
                            virtual_addr: stop,
                            virtual_size: remaining.virtual_size - extent,
                            raw_ptr: remaining.raw_ptr + extent,
                            raw_size: remaining.raw_size - extent,
                            ..remaining
                        };
                    }
                }
                if range.start >= end {
                    break;
                }
                start = range.end;
                if start >= end {
                    break;
                }
            }
            if remaining.virtual_size != 0 || s.virtual_size == 0 {
                output.push(remaining);
            }
        }
        Ok(output)
    }
}

fn clamp_prefix_for_relocs(
    table: Option<&[u8]>,
    base: usize,
    mut prefix: usize,
    max_prefix: usize,
    alignment: usize,
) -> usize {
    let Some(table) = table else {
        return max_prefix;
    };
    if prefix >= max_prefix {
        return max_prefix;
    }
    loop {
        let boundary = base + prefix;
        let mut next = prefix;
        let mut pos = 0;
        while pos < table.len() {
            let Some(header) = table.get(pos..pos + 8) else {
                return max_prefix;
            };
            let page = u32_le(header, 0) as usize;
            let size = u32_le(header, 4) as usize;
            if size < 8 || !size.is_multiple_of(2) {
                return max_prefix;
            }
            let Some(entries) = table.get(pos + 8..pos + size) else {
                return max_prefix;
            };
            for entry in entries.as_chunks::<2>().0 {
                let field = u16_le(entry, 0);
                let kind = field >> 12;
                if kind == 0 {
                    continue;
                }
                let Some(rva) = page.checked_add(usize::from(field & 0xfff)) else {
                    return max_prefix;
                };
                if rva >= base + max_prefix {
                    continue;
                }
                if kind != IMAGE_REL_BASED_DIR64 {
                    if rva >= boundary {
                        next = max_prefix;
                    }
                } else if rva < boundary && rva.saturating_add(8) > boundary {
                    next = next.max(align_up(rva + 8 - base, alignment));
                }
            }
            pos += size;
        }
        next = next.min(max_prefix);
        if next == prefix {
            return prefix;
        }
        prefix = next;
    }
}

fn pdata_delta(bytes: &mut [u8]) {
    // Consecutive functions usually start at the next 16-byte boundary.
    // Rotate away the common two zero bits of aligned unwind RVAs while
    // preserving flagged entries and backwards references verbatim.
    let (mut predicted, mut last_unwind) = (0, 0);
    for tuple in bytes.as_chunks_mut::<12>().0 {
        let (begin, end, unwind) = (u32_le(tuple, 0), u32_le(tuple, 4), u32_le(tuple, 8));
        put_u32(tuple, 0, begin.wrapping_sub(predicted));
        put_u32(tuple, 4, end.wrapping_sub(begin));
        put_u32(tuple, 8, unwind.wrapping_sub(last_unwind).rotate_right(2));
        predicted = end.wrapping_add(15) & !15;
        last_unwind = unwind;
    }
}

pub(super) struct Relocations {
    pub native: Vec<u8>,
    pub replay: Vec<u8>,
    pub count: usize,
}

// Omit restored DIR64 slots from the loader's table.
pub(super) fn relocations(table: &[u8], plan: &Plan) -> Option<Relocations> {
    let mut native = Vec::new();
    let mut slots = Vec::new();
    let mut pos = 0;
    while pos < table.len() {
        let header = table.get(pos..pos + 8)?;
        let page = u32_le(header, 0);
        let size = u32_le(header, 4) as usize;
        if size < 8 || !size.is_multiple_of(2) {
            return None;
        }
        let block = native.len();
        native.extend_from_slice(header);
        for entry in table.get(pos + 8..pos + size)?.as_chunks::<2>().0 {
            let field = u16_le(entry, 0);
            if field >> 12 == 0 {
                continue;
            }
            let rva = page.checked_add(u32::from(field & 0xfff))?;
            if let Some(desc) = plan.descriptors.iter().find(|d| {
                overlaps(
                    rva as usize,
                    8,
                    (d.target_rva + d.native_prefix) as usize,
                    d.raw_size as usize,
                )
            }) {
                let start = desc.target_rva + desc.native_prefix;
                // Only code prefixes are writable during the replay.
                if field >> 12 != IMAGE_REL_BASED_DIR64
                    || rva < desc.target_rva
                    || (rva < start && desc.final_protect != RX)
                    || rva.checked_add(8)? > start + desc.raw_size
                {
                    return None;
                }
                slots.push(rva);
            } else {
                native.extend_from_slice(entry);
            }
        }
        if native.len() == block + 8 {
            native.truncate(block);
        } else {
            native.resize(align_up(native.len(), 4), 0);
            let len = native.len() - block;
            put_u32(&mut native, block + 4, len as u32);
        }
        pos += size;
    }
    if native.is_empty() && !table.is_empty() {
        native.extend_from_slice(&table[..8]);
        put_u32(&mut native, 4, 8);
    }
    slots.sort_unstable();
    Some(Relocations {
        native,
        replay: encode_gaps(&slots),
        count: slots.len(),
    })
}

// A positive ULEB128 is a single gap. Zero introduces a count and
// stride, so even a long pointer array takes just a few bytes. Encode
// a duplicate RVA as a run of stride zero to preserve all additions.
fn encode_gaps(mut slots: &[u32]) -> Vec<u8> {
    let mut replay = Vec::new();
    let mut emit = |mut value: u32| {
        while value >= 128 {
            replay.push(value as u8 | 128);
            value >>= 7;
        }
        replay.push(value as u8);
    };
    let mut last = 0;
    while let Some(&first) = slots.first() {
        let gap = first - last;
        let count = 1 + slots.windows(2).take_while(|w| w[1] - w[0] == gap).count();
        if gap == 0 || count >= 3 {
            emit(0);
            emit(count as u32);
            emit(gap);
        } else {
            for _ in 0..count {
                emit(gap);
            }
        }
        last = slots[count - 1];
        slots = &slots[count..];
    }
    replay
}

#[test]
fn pe_replay_encodes_strides_and_preserves_duplicate_slots() {
    let dense: Vec<_> = (1..=98304).map(|i| i * 8).collect();
    assert_eq!(encode_gaps(&dense), [0, 0x80, 0x80, 6, 8]);
    assert_eq!(
        encode_gaps(&[1, 2, 2, 130, 258, 386, 393]),
        [1, 1, 0, 1, 0, 0, 3, 0x80, 1, 7]
    );
    assert!(encode_gaps(&[]).is_empty());
}
