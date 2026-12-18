use super::{PAGE_SIZE, Section, align_up, blocks, overlaps, put_u32, u16_le, u32_le};
use crate::{config::Bcj, image::RestoreSection, pack::Target};
use anyhow::Result;
use object::pe::*;
use std::ops::Range;

const RX: u32 = 0x20;
const R: u32 = 2;
const RW: u32 = 4;
const PDATA_DELTA: u32 = 1;

pub(super) struct Plan {
    pub payload: Vec<u8>,
    pub descriptors: Vec<RestoreSection>,
    pub direct: bool,
    decode_jobs: usize,
    target: Target,
}

impl Plan {
    pub fn new(
        text: Section,
        prefix: usize,
        code: blocks::Payload,
        target: Target,
        decode_jobs: usize,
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
            direct: decode_jobs == 1 && code.plz_direct,
            decode_jobs,
            target,
        }
    }

    // Each removed run is the suffix of one PE section. Splitting at the
    // next native page preserves all original addresses, including pointers
    // inside TLS, LoadConfig, debug records and the import lookup tables.
    pub fn data_sections(
        &mut self,
        bytes: &[u8],
        sections: &[Section],
        native: &[Range<usize>],
        exception: (usize, usize),
        alignment: usize,
    ) -> Result<Vec<Section>> {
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
            for range in native.iter().chain(std::iter::once(&(end..end))) {
                if range.end <= start {
                    continue;
                }
                let stop = range.start.min(end);
                let prefix = start - remaining.virtual_addr;
                let raw = stop.saturating_sub(start);
                let eligible = if filter == PDATA_DELTA {
                    start == base && stop == end && raw != 0
                } else {
                    raw >= PAGE_SIZE && (protect != RW || stop == end)
                };
                if eligible {
                    let pos = s.raw_ptr + (start - base);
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
                        blocks::compress(input, self.target, Bcj::Off, self.decode_jobs);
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
                        if self.direct && !compressed.plz_direct {
                            let stub =
                                |direct| align_up(self.target.stub(direct).bytes.len(), alignment);
                            overhead += stub(false).saturating_sub(stub(true));
                        }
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
                        self.direct &= compressed.plz_direct;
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

fn pdata_delta(bytes: &mut [u8]) {
    let (mut last_begin, mut last_unwind) = (0, 0);
    for tuple in bytes.as_chunks_mut::<12>().0 {
        let (begin, end, unwind) = (u32_le(tuple, 0), u32_le(tuple, 4), u32_le(tuple, 8));
        put_u32(tuple, 0, begin.wrapping_sub(last_begin));
        put_u32(tuple, 4, end.wrapping_sub(begin));
        put_u32(tuple, 8, unwind.wrapping_sub(last_unwind));
        (last_begin, last_unwind) = (begin, unwind);
    }
}

pub(super) struct Relocations {
    pub native: Vec<u8>,
    pub replay: Vec<u8>,
    pub count: usize,
    pub chunks: Vec<(usize, u16)>,
}

// Omit restored DIR64 slots from the loader's table. Encode their sorted
// RVA gaps in base 128 so dense pointer arrays cost one byte per slot.
pub(super) fn relocations(
    table: &[u8],
    plan: &Plan,
    lazy: blocks::LazyLayout,
) -> Option<Relocations> {
    let mut native = Vec::new();
    let mut slots = Vec::new();
    let mut chunks = Vec::new();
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
                if lazy.count != 0 && desc.final_protect == RX {
                    // A DIR64 word must belong to one independent chunk.
                    let rel = rva.checked_sub(start)? as usize;
                    let within = rel % blocks::CHUNK;
                    if within + 8 > blocks::CHUNK {
                        return None;
                    }
                    chunks.push((lazy.swap(rel / blocks::CHUNK), within as u16));
                } else {
                    slots.push(rva);
                }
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
    let mut replay = Vec::new();
    let mut last = 0;
    for &rva in &slots {
        let mut gap = rva - last;
        while gap >= 128 {
            replay.push(gap as u8 | 128);
            gap >>= 7;
        }
        replay.push(gap as u8);
        last = rva;
    }
    Some(Relocations {
        chunks,
        native,
        replay,
        count: slots.len(),
    })
}
