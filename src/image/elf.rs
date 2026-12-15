mod dynamic;
mod early;
#[cfg(test)]
mod tests;

use super::{CodeStats, StubConfig, blocks};
use crate::{
    config::{Bcj, Codec},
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
    bytes: &[u8],
    codec: Codec,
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
        || e_phentsize < 56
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
    // Leave a contiguous native prefix for everything the loader must
    // access before e_entry. No additional PT_LOAD or new runtime mapping
    // format is needed for a partially compressed segment.
    let page_align = if target.arm() {
        seg.align.clamp(4096, 65536)
    } else {
        4096
    };
    let mut keep_until = seg.vaddr;
    if seg.offset == 0 {
        keep_until = seg.vaddr.saturating_add(ph_end);
    }
    for p in &phdrs {
        if matches!(
            p.typ,
            PT_PHDR | PT_INTERP | PT_NOTE | PT_GNU_EH_FRAME | PT_DYNAMIC | PT_TLS | PT_GNU_RELRO
        ) && p.vaddr < seg.vaddr + seg.memsz
        {
            keep_until = keep_until.max(p.vaddr.saturating_add(p.memsz));
        }
    }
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
            let Some(info) = early::inspect(bytes, seg, target, codec, init, kind) else {
                return Ok(None);
            };
            keep_until = keep_until.max(info.end);
            library_init = Some(info);
        } else if let Some(preinit) = required.preinit {
            if !has_runtime || !phdrs.iter().any(|p| p.typ == PT_INTERP) {
                return Ok(None);
            }
            let Some(info) =
                early::inspect(bytes, seg, target, codec, preinit, Runtime::Executable)
            else {
                return Ok(None);
            };
            keep_until = keep_until.max(info.end);
        }
        keep_until = keep_until.max(required.end);
    }
    keep_until = keep_until.max(seg.vaddr.saturating_add(code_prefix));
    let Some(target_vaddr) = keep_until.checked_next_multiple_of(page_align) else {
        return Ok(None);
    };
    let keep_len = target_vaddr - seg.vaddr;
    if seg.filesz.saturating_sub(keep_len) < 16384 {
        return Ok(None);
    }
    let target_off = seg.offset + keep_len;
    let target_filesz = seg.filesz - keep_len;
    let seg_end = seg.offset + seg.filesz;
    let Some(map_end) = (seg.vaddr + seg.memsz).checked_next_multiple_of(page_align) else {
        return Ok(None);
    };
    // Both the removed file range and the whole last mapped page must be
    // private to this load. A neighboring segment may share a boundary page.
    if !target_off.is_multiple_of(page_align)
        || ph_end > target_off
        || (e_shoff < seg_end && sh_end > target_off)
        || loads.iter().any(|p| {
            p.off != seg.off
                && ((p.filesz != 0 && p.offset < seg_end && p.offset + p.filesz > target_off)
                    || (p.memsz != 0 && p.vaddr < map_end && p.vaddr + p.memsz > target_vaddr))
        })
    {
        return Ok(None);
    }

    let raw_slice = &bytes[target_off..target_off + target_filesz];
    let blocks::Payload {
        bytes: payload,
        bcj_blocks,
        bcj_saved,
    } = blocks::compress(codec, raw_slice, target, bcj, 1)?;
    let stub = target.stub(codec);
    let c_len = if library { 0 } else { stub.bytes.len() } + payload.len();
    // The compressed suffix starts on a page boundary. The load's initial
    // offset itself need not be aligned, notably in LLD output.
    let new_seg_filesz = keep_len + c_len.next_multiple_of(page_align);
    let shift_align = loads
        .iter()
        .filter(|p| p.offset >= seg_end)
        .fold(page_align, |align, p| align.max(p.align));
    let avail = seg.filesz.saturating_sub(new_seg_filesz);
    let delta = (avail / shift_align) * shift_align;
    if delta < MIN_SAVING.max(page_align) {
        return Ok(None);
    }
    let mut out = Vec::with_capacity(bytes.len() - delta);
    out.extend_from_slice(&bytes[..target_off]);
    if !library {
        let cfg = StubConfig {
            stub_size: stub.bytes.len() as u64,
            payload_delta: (stub.bytes.len() - stub.cfg_offset) as i64,
            payload_size: payload.len() as u64,
            target_delta: -(stub.cfg_offset as i64),
            target_raw_size: target_filesz as u64,
            target_map_size: (map_end - target_vaddr) as u64,
            entry_delta: e_entry.wrapping_sub(target_vaddr + stub.cfg_offset) as i64,
            page_size: page_align as u64,
            ..StubConfig::default()
        };
        let encoded = cfg.encode();
        out.extend_from_slice(stub.bytes);
        let start = target_off + stub.cfg_offset;
        out[start..start + encoded.len()].copy_from_slice(&encoded);
        put_u64(&mut out, 24, target_vaddr as u64);
    }
    out.extend_from_slice(&payload);
    out.resize(seg_end - delta, 0);
    out.extend_from_slice(&bytes[seg_end..]);

    // Libraries keep e_entry zero. The linked initializer and its decoder
    // are already resident in the file-backed prefix.
    if let Some(info) = library_init {
        let offset = if info.marker_offset >= seg_end {
            info.marker_offset - delta
        } else if info.marker_offset + 48 <= target_off {
            info.marker_offset
        } else {
            return Ok(None);
        };
        put_u64(
            &mut out,
            offset + 16,
            target_vaddr.wrapping_sub(info.marker_address) as u64,
        );
        put_u64(&mut out, offset + 24, target_filesz as u64);
        put_u64(&mut out, offset + 32, payload.len() as u64);
        put_u64(&mut out, offset + 40, (map_end - target_vaddr) as u64);
    }
    if e_shoff >= seg_end {
        put_u64(&mut out, 40, (e_shoff - delta) as u64);
    }

    // Update program headers.
    put_u64(&mut out, seg.off + 32, new_seg_filesz as u64);
    for p in &phdrs {
        if p.offset >= seg_end {
            put_u64(&mut out, p.off + 8, (p.offset - delta) as u64);
        }
    }

    // An affected section no longer has a complete on-disk representation.
    // Preserve its address, extent and index, including a native prefix
    // that may share the same .text section with the compressed suffix.
    let new_shoff = u64_le(&out, 40) as usize;
    for i in 0..e_shnum {
        let sh_off = new_shoff + i * e_shentsize;
        let sh_type = u32_le(&out, sh_off + 4);
        let sh_offset = u64_le(&out, sh_off + 24) as usize;
        if sh_offset >= seg_end {
            put_u64(&mut out, sh_off + 24, (sh_offset - delta) as u64);
        } else if sh_type != SHT_NOBITS
            && sh_offset.saturating_add(u64_le(&out, sh_off + 32) as usize) > target_off
        {
            put_u32(&mut out, sh_off + 4, SHT_NOBITS);
            if sh_offset > target_off {
                put_u64(&mut out, sh_off + 24, target_off as u64);
            }
        }
    }

    let stats = CodeStats {
        bcj_blocks,
        bcj_saved,
        parallel_assets: 0,
        raw: target_filesz as u64,
        packed: payload.len() as u64,
        saved: delta as u64,
        decode_jobs: 1,
        prefix: keep_len,
        target,
    };
    Ok(Some((out, stats)))
}
