mod dynamic;
mod early;
#[cfg(test)]
mod tests;

use super::{CodeStats, StubConfig, blocks};
use crate::{
    codec::encoder,
    config::Bcj,
    pack::{Runtime, Target},
};
use anyhow::Result;
use object::elf::*;

const MIN_SAVING: usize = 4096;

#[derive(Clone, Copy)]
struct Phdr {
    off: usize,
    typ: u32,
    flags: u32,
    offset: usize,
    vaddr: usize,
    filesz: usize,
    memsz: usize,
    align: usize,
}

// The stub reads compressed blocks directly from the original mapping.
// The restored pages replace it only after the last block is decoded.
struct Suffix {
    segment: Phdr,
    address: usize,
    offset: usize,
    end: usize,
    map_size: usize,
    shift_align: usize,
    payload: blocks::Payload,
    delta: usize,
    filesz: usize,
}

impl Suffix {
    fn tail(&self) -> usize {
        self.segment.offset + self.segment.filesz - self.end
    }

    fn raw_size(&self) -> usize {
        self.end - self.offset
    }

    fn saving(&self, extra: usize) -> usize {
        let available = (self.end - self.segment.offset).saturating_sub(self.filesz + extra);
        available / self.shift_align * self.shift_align
    }

    fn fit(&mut self, header: usize, page: usize, extra: usize) -> bool {
        // The extra program headers can share the last file page with
        // the payload. They have their own permanent read-only mapping.
        // For a large-page ELF running on a 4 KiB kernel, keep the full
        // file-backed page up to the start of the BSS reservation.
        let align = if extra != 0 && page == 4096 { 8 } else { page };
        let extent = (header + self.payload.bytes.len()).next_multiple_of(align);
        self.filesz = self.offset - self.segment.offset + extent;
        self.delta = self.saving(extra);
        self.delta >= MIN_SAVING.max(page)
    }
}

// Linux can give the anonymous tail of an executable PT_LOAD both write
// and execute permission. End the RX mapping at the last file-backed page
// and reserve the rest with a separate non-executable load. The expanded
// program headers live in the space saved by compression, mapped read-only
// above the image so they survive replacement of the original code pages.
fn reserve_code_tail(
    out: &mut [u8],
    phdrs: &[Phdr],
    code: &Suffix,
    split_ro: Option<&Suffix>,
    page: usize,
    table_size: usize,
) -> Option<()> {
    let rx = code.segment;
    let offset = (u64_le(out, rx.off + 8) as usize).checked_add(code.filesz)?;
    let tail = rx
        .vaddr
        .checked_add(code.filesz)?
        .checked_next_multiple_of(page)?;
    let table_va = phdrs
        .iter()
        .filter(|p| p.typ == PT_LOAD)
        .map(|p| p.vaddr + p.memsz)
        .max()?
        .checked_next_multiple_of(page)?
        .checked_add(offset % page)?;
    table_va.checked_add(table_size)?;
    let mut table = Vec::with_capacity(table_size);
    let header =
        |kind: u32, offset: usize, address: usize, filesz: usize, memsz: usize, align: usize| {
            let mut b = [0u8; 56];
            put_u32(&mut b, 0, kind);
            put_u32(&mut b, 4, PF_R);
            put_u64(&mut b, 8, offset as u64);
            put_u64(&mut b, 16, address as u64);
            put_u64(&mut b, 24, address as u64);
            put_u64(&mut b, 32, filesz as u64);
            put_u64(&mut b, 40, memsz as u64);
            put_u64(&mut b, 48, align as u64);
            b
        };
    table.extend_from_slice(&header(
        PT_PHDR, offset, table_va, table_size, table_size, 8,
    ));
    for p in phdrs {
        if p.typ == PT_PHDR {
            continue;
        }
        let mut original: [u8; 56] = out[p.off..p.off + 56].try_into().ok()?;
        if p.off == rx.off {
            put_u64(&mut original, 40, code.filesz as u64);
            table.extend_from_slice(&original);
            table.extend_from_slice(&header(
                PT_LOAD,
                offset & !(page - 1),
                tail,
                0,
                rx.vaddr + rx.memsz - tail,
                page,
            ));
        } else if let Some(ro) = split_ro.filter(|r| r.segment.off == p.off) {
            // A trailing ABI note must be visible to the loader before
            // e_entry. Map the original last page, including its padding.
            let prefix = ro.end - p.offset;
            let start = u64_le(&original, 8) as usize + prefix - ro.delta;
            put_u64(&mut original, 40, prefix as u64);
            table.extend_from_slice(&original);
            table.extend_from_slice(&header(
                PT_LOAD,
                start,
                p.vaddr + prefix,
                ro.tail(),
                p.memsz - prefix,
                page,
            ));
        } else {
            table.extend_from_slice(&original);
        }
    }
    table.extend_from_slice(&header(
        PT_LOAD, offset, table_va, table_size, table_size, page,
    ));
    debug_assert_eq!(table.len(), table_size);
    out.get_mut(offset..offset + table_size)?
        .copy_from_slice(&table);
    put_u64(out, 32, offset as u64);
    out[56..58].copy_from_slice(&((table_size / 56) as u16).to_le_bytes());
    Some(())
}

fn u16_le(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes(b[off..off + 2].try_into().unwrap())
}

fn u32_le(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(b[off..off + 4].try_into().unwrap())
}

fn u64_le(b: &[u8], off: usize) -> u64 {
    u64::from_le_bytes(b[off..off + 8].try_into().unwrap())
}

fn put_u32(b: &mut [u8], off: usize, v: u32) {
    b[off..off + 4].copy_from_slice(&v.to_le_bytes());
}

fn put_u64(b: &mut [u8], off: usize, v: u64) {
    b[off..off + 8].copy_from_slice(&v.to_le_bytes());
}

pub fn pack(
    pool: &encoder::Pool,
    bytes: &[u8],
    has_runtime: bool,
    code_prefix: usize,
    bcj: Bcj,
) -> Result<Option<(Vec<u8>, CodeStats)>> {
    if bytes.len() < 64 || !bytes.starts_with(b"\x7fELF") || bytes[4] != 2 || bytes[5] != 1 {
        return Ok(None);
    }
    let e_type = u16_le(bytes, 16);
    if e_type != ET_EXEC && e_type != ET_DYN {
        return Ok(None);
    }
    let target = match u16_le(bytes, 18) {
        EM_X86_64 => Target::LinuxX64,
        EM_AARCH64 => Target::LinuxArm64,
        _ => return Ok(None),
    };
    let e_entry = u64_le(bytes, 24) as usize;
    let e_phoff = u64_le(bytes, 32) as usize;
    let e_shoff = u64_le(bytes, 40) as usize;
    let e_phentsize = u16_le(bytes, 54) as usize;
    let e_phnum = u16_le(bytes, 56) as usize;
    let e_shentsize = u16_le(bytes, 58) as usize;
    let e_shnum = u16_le(bytes, 60) as usize;
    let Some(ph_end) = e_phoff.checked_add(e_phnum * e_phentsize) else {
        return Ok(None);
    };
    let Some(sh_end) = e_shoff.checked_add(e_shnum * e_shentsize) else {
        return Ok(None);
    };
    let library = e_entry == 0;
    if (library && e_type != ET_DYN)
        || e_phnum == 0
        || e_phoff < 64
        || e_phentsize != 56
        || ph_end > bytes.len()
        || (e_shoff == 0) != (e_shnum == 0)
        || (e_shnum != 0 && e_shentsize < 64)
        || sh_end > bytes.len()
    {
        return Ok(None);
    }

    let mut phdrs = Vec::with_capacity(e_phnum);
    let mut loads = Vec::new();
    let mut dynamic_ph = None;
    for i in 0..e_phnum {
        let off = e_phoff + i * e_phentsize;
        let p = Phdr {
            off,
            typ: u32_le(bytes, off),
            flags: u32_le(bytes, off + 4),
            offset: u64_le(bytes, off + 8) as usize,
            vaddr: u64_le(bytes, off + 16) as usize,
            filesz: u64_le(bytes, off + 32) as usize,
            memsz: u64_le(bytes, off + 40) as usize,
            align: u64_le(bytes, off + 48) as usize,
        };
        if p.flags & (PF_X | PF_W) == PF_X | PF_W {
            return Ok(None);
        }
        if p.typ == PT_LOAD {
            if p.filesz > p.memsz
                || (p.align > 1 && !p.align.is_power_of_two())
                || p.offset
                    .checked_add(p.filesz)
                    .is_none_or(|end| end > bytes.len())
                || p.vaddr.checked_add(p.memsz).is_none()
            {
                return Ok(None);
            }
            loads.push(p);
        } else if p.typ == PT_DYNAMIC && dynamic_ph.replace(p).is_some() {
            return Ok(None);
        }
        phdrs.push(p);
    }

    if library && (dynamic_ph.is_none() || phdrs.iter().any(|p| p.typ == PT_INTERP)) {
        return Ok(None);
    }
    let mut executable = phdrs.iter().filter(|p| {
        p.typ == PT_LOAD
            && p.flags & (PF_R | PF_W | PF_X) == (PF_R | PF_X)
            && (library || (e_entry >= p.vaddr && e_entry < p.vaddr + p.filesz))
    });
    let Some(&seg) = executable.next() else {
        return Ok(None);
    };
    if seg.filesz < 16384 || executable.next().is_some() {
        return Ok(None);
    }
    let page_align = if target.arm() {
        loads
            .iter()
            .map(|p| p.align)
            .max()
            .unwrap()
            .clamp(4096, 65536)
    } else {
        4096
    };
    let suffix = |load: Phdr, mut keep: usize, filter| -> Result<Option<Suffix>> {
        let ro = load.flags & PF_X == 0;
        let mut end = load.offset + load.filesz;
        if load.offset < ph_end {
            keep = keep.max(load.vaddr.saturating_add(ph_end - load.offset));
        }
        for p in &phdrs {
            // The unwinder follows PT_GNU_EH_FRAME by VA after restoration.
            if matches!(p.typ, PT_LOAD | PT_NULL | PT_GNU_STACK) || (ro && p.typ == PT_GNU_EH_FRAME)
            {
                continue;
            }
            // GNU ld can place .note.ABI-tag after the unwind tables.
            // Keep its page mapped at the original VA without pinning the
            // entire read-only load. Require matching VA and file ranges.
            if load.flags == PF_R
                && p.typ == PT_NOTE
                && p.filesz != 0
                && p.filesz == p.memsz
                && p.offset >= load.offset
                && p.offset.checked_add(p.filesz) == Some(load.offset + load.filesz)
                && p.vaddr == load.vaddr + (p.offset - load.offset)
            {
                end = end.min(p.offset & !(page_align - 1));
                continue;
            }
            if p.vaddr < load.vaddr + load.memsz {
                keep = keep.max(p.vaddr.saturating_add(p.memsz.max(p.filesz)));
            }
            if p.offset < load.offset + load.filesz && p.filesz != 0 {
                let file_end = p.offset.saturating_add(p.filesz);
                keep = keep.max(
                    load.vaddr
                        .saturating_add(file_end.saturating_sub(load.offset)),
                );
            }
        }
        let Some(address) = keep.checked_next_multiple_of(page_align) else {
            return Ok(None);
        };
        let prefix = address - load.vaddr;
        if end.saturating_sub(load.offset).saturating_sub(prefix)
            < if ro { page_align * 2 } else { 16384 }
        {
            return Ok(None);
        }
        let offset = load.offset + prefix;
        let extent = if end < load.offset + load.filesz {
            end - load.offset
        } else {
            load.memsz
        };
        let Some(map_end) = (load.vaddr + extent).checked_next_multiple_of(page_align) else {
            return Ok(None);
        };
        // Both the removed file bytes and the last mapped page must be
        // private. In particular LLD loads may share a file boundary page.
        if !offset.is_multiple_of(page_align)
            || (e_shoff < end && sh_end > offset)
            || loads.iter().any(|p| {
                p.off != load.off
                    && ((p.filesz != 0 && p.offset < end && p.offset + p.filesz > offset)
                        || (p.memsz != 0 && p.vaddr < map_end && p.vaddr + p.memsz > address))
            })
        {
            return Ok(None);
        }
        let shift_align = loads
            .iter()
            .filter(|p| p.offset >= end)
            .fold(page_align, |align, p| align.max(p.align));
        Ok(Some(Suffix {
            segment: load,
            address,
            offset,
            end,
            // The kernel rounds the length to the actual system page.
            // A larger link-time p_align can include an unmapped gap.
            map_size: extent - prefix,
            shift_align,
            payload: blocks::compress(pool, &bytes[offset..end], target, filter, 1),
            delta: 0,
            filesz: 0,
        }))
    };
    let mut keep_until = seg.vaddr.saturating_add(code_prefix);
    let mut early_data = library;
    let mut library_init = None;
    if let Some(dynamic) = dynamic_ph {
        let Some(required) = dynamic::scan(bytes, &loads, seg, dynamic, target, library) else {
            return Ok(None);
        };
        if library {
            let (init, kind) = match (required.preinit, required.init, required.first_init) {
                (None, Some(init), _) => (init, Runtime::NativeAotLibrary),
                (None, None, Some(init)) => (init, Runtime::ZigAotLibrary),
                _ => return Ok(None),
            };
            let Some(info) = early::inspect(bytes, seg, target, init, kind) else {
                return Ok(None);
            };
            keep_until = keep_until.max(info.end);
            library_init = Some(info);
        } else if let Some(preinit) = required.preinit {
            early_data = true;
            if !has_runtime || !phdrs.iter().any(|p| p.typ == PT_INTERP) {
                return Ok(None);
            }
            let Some(info) = early::inspect(bytes, seg, target, preinit, Runtime::Executable)
            else {
                return Ok(None);
            };
            keep_until = keep_until.max(info.end);
        }
        keep_until = keep_until.max(required.end);
    }
    let Some(mut code) = suffix(seg, keep_until, bcj)? else {
        return Ok(None);
    };
    let base_table = if library {
        0
    } else {
        (phdrs.iter().filter(|p| p.typ != PT_PHDR).count() + 3) * 56
    };
    let stub = target.stub(false);
    let header = if library { 0 } else { stub.bytes.len() };
    if base_table > 65536 || !code.fit(header, page_align, base_table) {
        return Ok(None);
    }
    let mut table_size = base_table;
    let mut delta = code.delta;
    // A preinitializer can consume constants or Stage A records before
    // e_entry. Only entry-driven images can defer the read-only load.
    let mut ro: Option<Suffix> = None;
    if !early_data {
        for &load in loads
            .iter()
            .filter(|p| p.flags & (PF_R | PF_W | PF_X) == PF_R)
        {
            let mut keep = load.vaddr;
            if let Some(dynamic) = dynamic_ph {
                let Some(required) = dynamic::scan(bytes, &loads, load, dynamic, target, false)
                else {
                    continue;
                };
                keep = keep.max(required.end);
            }
            let Some(mut candidate) = suffix(load, keep, Bcj::Off)? else {
                continue;
            };
            // A separate PT_LOAD for a trailing note can cost an entire
            // alignment unit in the code load. Compare total file savings
            // and keep the code-only layout if that header will not fit.
            let table = base_table + usize::from(candidate.tail() != 0) * 56;
            let code_delta = code.saving(table);
            if table <= 65536
                && code_delta >= MIN_SAVING.max(page_align)
                && candidate.fit(0, page_align, 0)
                && code_delta + candidate.delta > delta
            {
                table_size = table;
                code.delta = code_delta;
                delta = code_delta + candidate.delta;
                ro = Some(candidate);
            }
        }
    }
    let split_ro = ro.as_ref().filter(|r| r.tail() != 0);

    let mut runs: Vec<_> = std::iter::once(&code).chain(ro.iter()).collect();
    runs.sort_unstable_by_key(|r| r.offset);
    let mut out = Vec::with_capacity(bytes.len() - delta);
    let mut cursor = 0;
    for run in &runs {
        out.extend_from_slice(&bytes[cursor..run.offset]);
        let start = out.len();
        if run.segment.off == seg.off && !library {
            let cfg_va = code.address + stub.cfg_offset;
            let mut cfg = StubConfig {
                stub_size: stub.bytes.len() as u64,
                payload_delta: (stub.bytes.len() - stub.cfg_offset) as i64,
                payload_size: code.payload.bytes.len() as u64,
                target_delta: -(stub.cfg_offset as i64),
                target_raw_size: code.raw_size() as u64,
                target_map_size: code.map_size as u64,
                entry_delta: e_entry.wrapping_sub(cfg_va) as i64,
                page_size: page_align as u64,
                ..StubConfig::default()
            };
            if let Some(r) = &ro {
                cfg.ro_delta = r.address.wrapping_sub(cfg_va) as i64;
                cfg.ro_raw_size = r.raw_size() as u64;
                cfg.ro_map_size = r.map_size as u64;
                cfg.ro_payload_size = r.payload.bytes.len() as u64;
            }
            let encoded = cfg.encode();
            out.extend_from_slice(stub.bytes);
            let config = start + stub.cfg_offset;
            out[config..config + encoded.len()].copy_from_slice(&encoded);
            put_u64(&mut out, 24, code.address as u64);
        }
        out.extend_from_slice(&run.payload.bytes);
        out.resize(start + run.raw_size() - run.delta, 0);
        cursor = run.end;
        put_u64(&mut out, run.segment.off + 32, run.filesz as u64);
    }
    out.extend_from_slice(&bytes[cursor..]);

    // Translate original offsets once, including a section table after
    // both loads and a read-only load preceding the executable one.
    let translate = |offset: usize| {
        let shift: usize = runs
            .iter()
            .filter(|r| r.end <= offset)
            .map(|r| r.delta)
            .sum();
        offset - shift
    };
    if let Some(info) = library_init {
        if info.marker_offset < code.end && info.marker_offset + 48 > code.offset {
            return Ok(None);
        }
        let off = translate(info.marker_offset);
        put_u64(
            &mut out,
            off + 16,
            code.address.wrapping_sub(info.marker_address) as u64,
        );
        put_u64(&mut out, off + 24, code.raw_size() as u64);
        put_u64(&mut out, off + 32, code.payload.bytes.len() as u64);
        put_u64(&mut out, off + 40, code.map_size as u64);
    }
    for p in &phdrs {
        let mut offset = p.offset;
        if let Some(r) = &ro
            && p.typ == PT_GNU_EH_FRAME
            && p.offset < r.end
            && p.offset.saturating_add(p.filesz) > r.offset
        {
            offset = offset.min(r.offset);
            put_u64(
                &mut out,
                p.off + 32,
                r.offset.saturating_sub(p.offset) as u64,
            );
        }
        put_u64(&mut out, p.off + 8, translate(offset) as u64);
    }
    if !library
        && reserve_code_tail(&mut out, &phdrs, &code, split_ro, page_align, table_size).is_none()
    {
        return Ok(None);
    }
    let new_shoff = translate(e_shoff);
    put_u64(&mut out, 40, new_shoff as u64);
    for i in 0..e_shnum {
        let sh = new_shoff + i * e_shentsize;
        let mut offset = u64_le(&out, sh + 24) as usize;
        let size = u64_le(&out, sh + 32) as usize;
        if let Some(run) = runs
            .iter()
            .find(|r| offset < r.end && offset.saturating_add(size) > r.offset)
        {
            // Preserve the original section index, VA and extent.
            put_u32(&mut out, sh + 4, SHT_NOBITS);
            offset = offset.min(run.offset);
        }
        put_u64(&mut out, sh + 24, translate(offset) as u64);
    }

    let stats = CodeStats {
        bcj_blocks: code.payload.bcj_blocks,
        bcj_saved: code.payload.bcj_saved,
        parallel_assets: 0,
        raw: runs.iter().map(|r| r.raw_size() as u64).sum(),
        packed: runs.iter().map(|r| r.payload.bytes.len() as u64).sum(),
        saved: delta as u64,
        decode_jobs: 1,
        prefix: code.offset - seg.offset,
        target,
    };
    Ok(Some((out, stats)))
}
