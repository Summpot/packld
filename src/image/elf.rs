use super::{CODE_BLOCK_SIZE, CodeStats, FLAG_ZSTD, StubConfig};
use crate::{config::Codec, pack::Target};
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

fn align_up(v: usize, align: usize) -> usize {
    if align <= 1 {
        v
    } else {
        v.next_multiple_of(align)
    }
}

fn vaddr_to_off(loads: &[Phdr], vaddr: usize) -> Option<usize> {
    for p in loads {
        if vaddr >= p.vaddr && vaddr < p.vaddr + p.filesz {
            return Some(p.offset + (vaddr - p.vaddr));
        }
    }
    None
}

fn overlaps(a_start: usize, a_len: usize, b_start: usize, b_len: usize) -> bool {
    a_len != 0 && b_len != 0 && a_start < b_start + b_len && b_start < a_start + a_len
}

pub fn pack(bytes: &[u8], codec: Codec) -> Result<Option<(Vec<u8>, CodeStats)>> {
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
    if e_entry == 0
        || e_phnum == 0
        || e_phentsize < 56
        || e_phoff + e_phnum * e_phentsize > bytes.len()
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
            if p.offset + p.filesz > bytes.len() {
                return Ok(None);
            }
            loads.push(p);
        } else if p.typ == PT_DYNAMIC {
            dynamic_ph = Some(p);
        }
        phdrs.push(p);
    }

    let Some(exec_idx) = phdrs.iter().position(|p| {
        p.typ == PT_LOAD
            && (p.flags & PF_X) != 0
            && (p.flags & PF_W) == 0
            && p.filesz >= 16384
            && e_entry >= p.vaddr
            && e_entry < p.vaddr + p.memsz
    }) else {
        return Ok(None);
    };
    let seg = phdrs[exec_idx];
    let page_align = 4096usize;

    // Parse PT_DYNAMIC for relocation tables & metadata regions.
    let mut rela_vaddr = 0usize;
    let mut rela_sz = 0usize;
    let mut jmprel_vaddr = 0usize;
    let mut pltrel_sz = 0usize;
    let mut dyn_meta_end = 0usize;
    if let Some(dynp) = dynamic_ph
        && dynp.offset + dynp.filesz <= bytes.len()
    {
        let mut off = dynp.offset;
        while off + 16 <= dynp.offset + dynp.filesz {
            let tag = u64_le(bytes, off) as i64;
            let val = u64_le(bytes, off + 8) as usize;
            if tag == 0 {
                break;
            }
            match tag as u32 {
                // The dynamic loader can call these functions before e_entry.
                // Keep their native code available, including data initializers.
                DT_PREINIT_ARRAY | DT_PREINIT_ARRAYSZ if val != 0 => return Ok(None),
                DT_RELA => rela_vaddr = val,
                DT_RELASZ => rela_sz = val,
                DT_JMPREL => jmprel_vaddr = val,
                DT_PLTRELSZ => pltrel_sz = val,
                DT_HASH | DT_STRTAB | DT_SYMTAB | DT_GNU_HASH | DT_VERSYM | DT_VERNEED
                    if val >= seg.vaddr && val < seg.vaddr + seg.filesz =>
                {
                    dyn_meta_end = dyn_meta_end.max(val + 4096);
                }
                _ => {}
            }
            off += 16;
        }
    }

    let keep_len = if seg.offset == 0 {
        let mut meta_end = seg.vaddr + e_phoff + e_phnum * e_phentsize;
        for p in &phdrs {
            if matches!(
                p.typ,
                PT_PHDR | PT_INTERP | PT_NOTE | PT_GNU_EH_FRAME | PT_DYNAMIC | PT_TLS
            ) && overlaps(seg.vaddr, seg.memsz, p.vaddr, p.memsz)
            {
                meta_end = meta_end.max(p.vaddr + p.memsz);
            }
        }
        meta_end = meta_end.max(dyn_meta_end);
        let k = align_up(meta_end.saturating_sub(seg.vaddr), page_align);
        if k >= seg.filesz || seg.filesz - k < 16384 {
            return Ok(None);
        }
        k
    } else {
        for p in &phdrs {
            if matches!(
                p.typ,
                PT_PHDR | PT_INTERP | PT_NOTE | PT_GNU_EH_FRAME | PT_DYNAMIC | PT_TLS
            ) && overlaps(seg.vaddr, seg.memsz, p.vaddr, p.memsz)
            {
                return Ok(None);
            }
        }
        let aligned_start = align_up(seg.vaddr, page_align);
        let k = aligned_start - seg.vaddr;
        if k >= seg.filesz || seg.filesz - k < 16384 {
            return Ok(None);
        }
        k
    };

    let target_vaddr = seg.vaddr + keep_len;
    let target_off = seg.offset + keep_len;
    let target_filesz = seg.filesz - keep_len;
    let target_memsz = seg.memsz - keep_len;
    if target_vaddr % page_align != 0 || target_off % page_align != 0 || target_filesz < 16384 {
        return Ok(None);
    }

    // Ensure no dynamic relocation or IFUNC targets the compressed range.
    let irelative = if target.arm() {
        R_AARCH64_IRELATIVE
    } else {
        R_X86_64_IRELATIVE
    };
    for (tab_vaddr, tab_sz) in [(rela_vaddr, rela_sz), (jmprel_vaddr, pltrel_sz)] {
        if tab_vaddr == 0 || tab_sz == 0 {
            continue;
        }
        let Some(mut off) = vaddr_to_off(&loads, tab_vaddr) else {
            return Ok(None);
        };
        if off + tab_sz > bytes.len() {
            return Ok(None);
        }
        let end = off + tab_sz;
        while off + 24 <= end {
            let r_offset = u64_le(bytes, off) as usize;
            let r_info = u64_le(bytes, off + 8);
            let r_addend = u64_le(bytes, off + 16) as usize;
            let r_type = (r_info & 0xffff_ffff) as u32;
            if r_offset >= target_vaddr && r_offset < target_vaddr + target_memsz {
                return Ok(None);
            }
            if r_type == irelative
                && r_addend >= target_vaddr
                && r_addend < target_vaddr + target_memsz
            {
                return Ok(None);
            }
            off += 24;
        }
    }

    let raw_slice = &bytes[target_off..target_off + target_filesz];
    let payload = codec.compress_blocks(raw_slice, CODE_BLOCK_SIZE)?;
    let stub = target.stub(codec);
    let mut stub_bytes = stub.bytes.to_vec();
    let cfg_va = target_vaddr + stub.cfg_offset;
    let target_map_size = align_up(target_memsz, page_align);
    let cfg = StubConfig {
        stub_size: stub_bytes.len() as u64,
        payload_delta: (target_vaddr + stub_bytes.len()) as i64 - cfg_va as i64,
        payload_size: payload.len() as u64,
        target_delta: -(stub.cfg_offset as i64),
        target_raw_size: target_filesz as u64,
        target_map_size: target_map_size as u64,
        entry_delta: e_entry as i64 - cfg_va as i64,
        page_size: page_align as u64,
        flags: if matches!(codec, Codec::Zstd(_)) {
            FLAG_ZSTD
        } else {
            0
        },
        ..StubConfig::default()
    };
    stub_bytes[stub.cfg_offset..stub.cfg_offset + 120].copy_from_slice(&cfg.encode());

    let seg_end = seg.offset + seg.filesz;
    let mut shift_align = page_align;
    for p in &loads {
        if p.offset >= seg_end && p.align.is_power_of_two() && p.align <= 65536 {
            shift_align = shift_align.max(p.align);
        }
    }

    let c_len = stub_bytes.len() + payload.len();
    let new_seg_filesz = align_up(keep_len + c_len, page_align);
    let avail = seg.filesz.saturating_sub(new_seg_filesz);
    let delta = (avail / shift_align) * shift_align;
    if delta < MIN_SAVING.max(page_align) {
        return Ok(None);
    }

    // Verify subsequent PT_LOAD alignment invariant is preserved.
    for p in &loads {
        if p.offset >= seg_end && p.align > 1 && !delta.is_multiple_of(p.align) {
            return Ok(None);
        }
    }

    let mut out = Vec::with_capacity(bytes.len() - delta);
    out.extend_from_slice(&bytes[..target_off]);
    out.extend_from_slice(&stub_bytes);
    out.extend_from_slice(&payload);
    out.resize(seg_end - delta, 0);
    out.extend_from_slice(&bytes[seg_end..]);

    // Update ELF header.
    put_u64(&mut out, 24, target_vaddr as u64);
    if e_shoff >= seg_end {
        put_u64(&mut out, 40, (e_shoff - delta) as u64);
    }

    // Update program headers.
    put_u32(&mut out, seg.off + 4, PF_R | PF_X);
    put_u64(&mut out, seg.off + 32, new_seg_filesz as u64);
    for p in &phdrs {
        if p.offset >= seg_end {
            put_u64(&mut out, p.off + 8, (p.offset - delta) as u64);
        }
    }

    // Update section headers.
    if e_shoff != 0 && e_shentsize >= 64 && e_shnum > 0 {
        let new_shoff = if e_shoff >= seg_end {
            e_shoff - delta
        } else {
            e_shoff
        };
        if new_shoff + e_shnum * e_shentsize <= out.len() {
            for i in 0..e_shnum {
                let sh_off = new_shoff + i * e_shentsize;
                let sh_type = u32_le(&out, sh_off + 4);
                let sh_offset = u64_le(&out, sh_off + 24) as usize;
                if sh_offset >= seg_end {
                    put_u64(&mut out, sh_off + 24, (sh_offset - delta) as u64);
                } else if sh_offset >= target_off && sh_type != SHT_NOBITS {
                    put_u32(&mut out, sh_off + 4, SHT_NOBITS);
                    put_u64(&mut out, sh_off + 24, target_off as u64);
                }
            }
        }
    }

    let stats = CodeStats {
        raw: target_filesz as u64,
        packed: payload.len() as u64,
        saved: delta as u64,
        target,
    };
    Ok(Some((out, stats)))
}
