mod assets;
mod loader;
mod restore;

use super::{CODE_BLOCK_SIZE, CodeStats, blocks};
use crate::{
    config::{Config, LazyCode},
    pack::Target,
};
use anyhow::{Result, ensure};
use object::pe::*;

const MIN_SAVING: usize = 4096;
const PAGE_SIZE: usize = 4096;

#[derive(Clone, Copy)]
struct Section {
    header_off: usize,
    name: [u8; 8],
    virtual_size: usize,
    virtual_addr: usize,
    raw_size: usize,
    raw_ptr: usize,
    chars: u32,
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

fn put_u16(b: &mut [u8], off: usize, v: u16) {
    b[off..off + 2].copy_from_slice(&v.to_le_bytes());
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

fn rva_to_off(sections: &[Section], rva: usize) -> Option<usize> {
    for s in sections {
        if rva >= s.virtual_addr && rva < s.virtual_addr + s.raw_size {
            return Some(s.raw_ptr + (rva - s.virtual_addr));
        }
    }
    None
}

fn overlaps(a_start: usize, a_len: usize, b_start: usize, b_len: usize) -> bool {
    a_len != 0 && b_len != 0 && a_start < b_start + b_len && b_start < a_start + a_len
}

pub fn pack(
    bytes: &[u8],
    config: &Config,
    plain_assets: bool,
) -> Result<Option<(Vec<u8>, CodeStats)>> {
    if bytes.len() < 0x100 || !bytes.starts_with(b"MZ") {
        return Ok(None);
    }
    let e_lfanew = u32_le(bytes, 0x3c) as usize;
    if e_lfanew + 24 + 112 > bytes.len() || &bytes[e_lfanew..e_lfanew + 4] != b"PE\0\0" {
        return Ok(None);
    }
    let coff_off = e_lfanew + 4;
    let machine = u16_le(bytes, coff_off);
    let target = match machine {
        IMAGE_FILE_MACHINE_AMD64 => Target::WindowsX64,
        IMAGE_FILE_MACHINE_ARM64 => Target::WindowsArm64,
        _ => return Ok(None),
    };
    let num_sections = u16_le(bytes, coff_off + 2) as usize;
    let size_of_opt = u16_le(bytes, coff_off + 16) as usize;
    let opt_off = coff_off + 20;
    if size_of_opt < 112 || opt_off + size_of_opt + num_sections * 40 > bytes.len() {
        return Ok(None);
    }
    if u16_le(bytes, opt_off) != IMAGE_NT_OPTIONAL_HDR64_MAGIC {
        return Ok(None);
    }
    let entry_rva = u32_le(bytes, opt_off + 16) as usize;
    let subsystem = u16_le(bytes, opt_off + 68);
    let dll_chars = u16_le(bytes, opt_off + 70);
    if entry_rva == 0 || subsystem == 1 || (dll_chars & 0x4000) != 0 {
        return Ok(None);
    }
    let image_base = u64_le(bytes, opt_off + 24);
    let section_align = u32_le(bytes, opt_off + 32) as usize;
    let file_align = u32_le(bytes, opt_off + 36) as usize;
    let size_of_headers = u32_le(bytes, opt_off + 60) as usize;
    let num_dirs = u32_le(bytes, opt_off + 108) as usize;
    let dirs_off = opt_off + 112;
    if !file_align.is_power_of_two()
        || !section_align.is_power_of_two()
        || section_align < PAGE_SIZE
        || file_align > section_align
        || num_dirs < 15
        || dirs_off + num_dirs * 8 > opt_off + size_of_opt
    {
        return Ok(None);
    }
    let dir = |i: usize| -> (usize, usize) {
        if i >= num_dirs {
            (0, 0)
        } else {
            (
                u32_le(bytes, dirs_off + i * 8) as usize,
                u32_le(bytes, dirs_off + i * 8 + 4) as usize,
            )
        }
    };
    // Skip signed (SECURITY=4) or CLR (.NET=14) images.
    if dir(4).1 != 0 || dir(14).1 != 0 {
        return Ok(None);
    }

    let sec_table_off = opt_off + size_of_opt;
    let mut sections: Vec<Section> = Vec::with_capacity(num_sections);
    let mut max_raw_end = size_of_headers;
    for i in 0..num_sections {
        let off = sec_table_off + i * 40;
        let name: [u8; 8] = bytes[off..off + 8].try_into().unwrap();
        if &name[..7] == b".pkstub" || &name[..7] == b".pkdata" || &name[..7] == b".pkmeta" {
            return Ok(None);
        }
        let virtual_size = u32_le(bytes, off + 8) as usize;
        let virtual_addr = u32_le(bytes, off + 12) as usize;
        let raw_size = u32_le(bytes, off + 16) as usize;
        let raw_ptr = u32_le(bytes, off + 20) as usize;
        let chars = u32_le(bytes, off + 36);
        if chars & (IMAGE_SCN_MEM_WRITE | IMAGE_SCN_MEM_EXECUTE)
            == IMAGE_SCN_MEM_WRITE | IMAGE_SCN_MEM_EXECUTE
            || !virtual_addr.is_multiple_of(section_align)
            || virtual_addr + virtual_size.max(raw_size) > u32::MAX as usize - section_align
            || sections
                .last()
                .is_some_and(|s| s.virtual_addr + s.virtual_size.max(s.raw_size) > virtual_addr)
        {
            return Ok(None);
        }
        if raw_size > 0 {
            if raw_ptr < size_of_headers
                || raw_ptr + raw_size > bytes.len()
                || !raw_size.is_multiple_of(file_align)
            {
                return Ok(None);
            }
            max_raw_end = max_raw_end.max(raw_ptr + raw_size);
        }
        sections.push(Section {
            header_off: off,
            name,
            virtual_size,
            virtual_addr,
            raw_size,
            raw_ptr,
            chars,
        });
    }
    if bytes.len() > align_up(max_raw_end, file_align) {
        return Ok(None);
    }

    let Some(text_idx) = sections.iter().position(|s| {
        (s.name == *b".text\0\0\0" || s.name.starts_with(b".text\0"))
            && (s.chars & IMAGE_SCN_MEM_EXECUTE) != 0
            && (s.chars & IMAGE_SCN_MEM_WRITE) == 0
            && s.raw_size >= 8192
            && s.virtual_size > 0
            && s.raw_ptr > 0
    }) else {
        return Ok(None);
    };
    let text = sections[text_idx];
    for i in [0, 1, 2, 3, 5, 6, 9, 10, 12, 13] {
        let (drva, dlen) = dir(i);
        if overlaps(text.virtual_addr, text.virtual_size, drva, dlen) {
            return Ok(None);
        }
    }

    let text_raw_size = text.raw_size.min(text.virtual_size);
    let Some(prefix) = config
        .code_prefix
        .checked_next_multiple_of(PAGE_SIZE.max(file_align))
    else {
        return Ok(None);
    };
    if text_raw_size.saturating_sub(prefix) < 8192 {
        return Ok(None);
    }
    let text_bytes = &bytes[text.raw_ptr + prefix..text.raw_ptr + text_raw_size];

    // Check TLS callbacks.
    let (tls_rva, tls_size) = dir(9);
    let mut tls_cb_field_file_off = None;
    let mut orig_tls_cbs: Vec<u64> = Vec::new();
    if tls_rva != 0 {
        if tls_size < 40 {
            return Ok(None);
        }
        let Some(tls_off) = rva_to_off(&sections, tls_rva) else {
            return Ok(None);
        };
        if tls_off + 40 > bytes.len() {
            return Ok(None);
        }
        let cb_va = u64_le(bytes, tls_off + 24);
        if cb_va != 0 {
            let Some(cb_rva) = cb_va.checked_sub(image_base).map(|v| v as usize) else {
                return Ok(None);
            };
            let Some(mut cb_off) = rva_to_off(&sections, cb_rva) else {
                return Ok(None);
            };
            loop {
                if cb_off + 8 > bytes.len() {
                    return Ok(None);
                }
                let val = u64_le(bytes, cb_off);
                if val == 0 {
                    break;
                }
                orig_tls_cbs.push(val);
                cb_off += 8;
            }
            if !orig_tls_cbs.is_empty() {
                tls_cb_field_file_off = Some(tls_off + 24);
            }
        }
    }

    // TLS callbacks and DLL entries run under the loader lock. Never wait
    // for worker threads there. Also keep exported EXEs serial since a DLL
    // may call an export on thread attach before .text has been restored.
    // A DLL can unload while a process-wide handler is still installed.
    let lazy = config.lazy_code != LazyCode::Off
        && u16_le(bytes, coff_off + 18) & IMAGE_FILE_DLL == 0
        && text_bytes.len() > blocks::CHUNK;
    let decode_jobs = if !orig_tls_cbs.is_empty()
        || u16_le(bytes, coff_off + 18) & IMAGE_FILE_DLL != 0
        || dir(0).0 != 0
    {
        1
    } else if lazy {
        // Limit by the actual asset and hot chunk counts below.
        config.decode_jobs
    } else {
        // Amortize thread startup across at least four full blocks per job.
        config
            .decode_jobs
            .min((text_bytes.len() / (4 * CODE_BLOCK_SIZE)).max(1))
    };

    let assets = if plain_assets && decode_jobs > 1 {
        assets::find(bytes, &sections, image_base).unwrap_or_default()
    } else {
        assets::Batch::default()
    };

    // Collect existing IMAGE_IMPORT_DESCRIPTORs (20 bytes each, excluding null terminator).
    let (imp_rva, imp_size) = dir(1);
    let mut orig_imports = Vec::new();
    if imp_rva != 0 {
        if imp_size < 20 {
            return Ok(None);
        }
        let Some(mut off) = rva_to_off(&sections, imp_rva) else {
            return Ok(None);
        };
        loop {
            let Some(desc) = bytes.get(off..off + 20) else {
                return Ok(None);
            };
            if desc.iter().all(|&b| b == 0) {
                break;
            }
            orig_imports.extend_from_slice(desc);
            off += 20;
        }
    }

    let code = if lazy {
        blocks::lazy_with_startup(
            text_bytes,
            target,
            config.bcj,
            config.lazy_code,
            entry_rva.wrapping_sub(text.virtual_addr + prefix),
            text.virtual_addr + prefix,
            &config.startup,
        )?
    } else {
        blocks::compress(text_bytes, target, config.bcj, decode_jobs)
    };
    let chunks = code.lazy;
    let decode_jobs = if lazy {
        decode_jobs.min(assets.count.max(chunks.hot).max(1))
    } else {
        decode_jobs
    };
    let (bcj_blocks, bcj_saved) = (code.bcj_blocks, code.bcj_saved);
    let mut plan = restore::Plan::new(text, prefix, code, target, decode_jobs);
    let mut layout = if section_align == PAGE_SIZE
        && file_align <= PAGE_SIZE
        && let Some(ranges) =
            loader::native_ranges(bytes, &sections, image_base, dir, &orig_imports)
    {
        if ranges.iter().any(|r| {
            overlaps(
                text.virtual_addr + prefix,
                text_bytes.len(),
                r.start,
                r.len(),
            )
        }) {
            return Ok(None);
        }
        plan.data_sections(bytes, &sections, &ranges, dir(3), file_align)?
    } else {
        sections.clone()
    };
    let (reloc_dir_rva, reloc_dir_size) = dir(5);
    let mut patched_reloc = None;
    let mut reloc_count = 0;
    let mut replay = Vec::new();
    let mut chunk_replay = Vec::new();
    if reloc_dir_size != 0 {
        let Some(off) = rva_to_off(&sections, reloc_dir_rva) else {
            return Ok(None);
        };
        let Some(table) = bytes.get(off..off + reloc_dir_size) else {
            return Ok(None);
        };
        let Some(mut relocs) = restore::relocations(table, &plan, chunks) else {
            return Ok(None);
        };
        if lazy {
            chunk_replay = chunks.set_relocations(&mut plan.payload, &mut relocs.chunks)?;
        }
        reloc_count = relocs.count;
        replay = relocs.replay;
        patched_reloc = Some(relocs.native);
    }
    let plz_direct = plan.direct;
    let stub = if lazy {
        target.lazy_stub()
    } else {
        target.stub(plz_direct)
    };
    let stub_tls_off = stub.tls_offset.expect("PE stub must expose tls_offset");

    // Layout new RVAs after all existing sections.
    let max_va_end = sections
        .iter()
        .map(|s| s.virtual_addr + s.virtual_size.max(s.raw_size))
        .max()
        .unwrap_or(0);
    let pkstub_rva = align_up(max_va_end, section_align);
    let pkstub_vsize = stub.bytes.len();
    let pkdata_rva = align_up(pkstub_rva + pkstub_vsize, section_align);

    let mut pkdata = plan.payload;
    let payload_size = pkdata.len();
    for desc in &plan.descriptors {
        desc.append_to(&mut pkdata);
    }
    // Parallel stubs (eager and lazy) read the sealing spans after the descriptors.
    // The compact single-worker stub never claims a CRT batch.
    for &(rva, len) in &assets.seals {
        pkdata.extend_from_slice(&rva.to_le_bytes());
        pkdata.extend_from_slice(&len.to_le_bytes());
    }
    pkdata.extend_from_slice(&chunk_replay);
    let relocs_off = pkdata.len();
    pkdata.extend_from_slice(&replay);
    // Only eager payloads, descriptors and replay gaps expire at entry.
    // Keep all loader-visible tables on separate pages from that prefix.
    pkdata.resize(align_up(pkdata.len(), if lazy { 8 } else { PAGE_SIZE }), 0);

    let imp_dir_off = pkdata.len();
    let new_imp_dir_size = orig_imports.len() + 20 + 20;
    pkdata.extend_from_slice(&orig_imports);
    let new_desc_off = pkdata.len();
    pkdata.resize(pkdata.len() + 40, 0); // new KERNEL32 descriptor + 20-byte null terminator
    pkdata.resize(align_up(pkdata.len(), 8), 0);

    // IAT order must match PkMeta in runtime/stub_pe.c.
    let imports = [
        b"VirtualProtect\0".as_slice(),
        b"FlushInstructionCache\0",
        b"CreateThread\0",
        b"WaitForSingleObject\0",
        b"CloseHandle\0",
        b"GetProcessAffinityMask\0",
        b"VirtualAlloc\0",
        b"VirtualFree\0",
        b"AddVectoredExceptionHandler\0",
        b"RemoveVectoredExceptionHandler\0",
        b"IsDebuggerPresent\0",
    ];
    let mut imports = imports.to_vec();
    if !lazy {
        imports.truncate(if decode_jobs > 1 { 6 } else { 2 });
        imports.insert(2, b"VirtualUnlock\0");
    }
    let ilt_off = pkdata.len();
    pkdata.resize(ilt_off + (imports.len() + 1) * 8, 0);

    let dll_name_off = pkdata.len();
    pkdata.extend_from_slice(b"KERNEL32.dll\0");
    pkdata.resize(align_up(pkdata.len(), 2), 0);

    let mut hint_rvas = vec![0u64; imports.len()];
    for (idx, name) in imports.iter().enumerate() {
        let off = pkdata.len();
        hint_rvas[idx] = (pkdata_rva + off) as u64;
        pkdata.extend_from_slice(&0u16.to_le_bytes());
        pkdata.extend_from_slice(name);
        pkdata.resize(align_up(pkdata.len(), 2), 0);
    }

    for (idx, &rva) in hint_rvas.iter().enumerate() {
        put_u64(&mut pkdata, ilt_off + idx * 8, rva);
    }

    // A small residual relocation directory can share the last file
    // block of .pkdata. TLS callbacks also require a new relocation block
    // for the callback addresses in .pkmeta.
    let mut ext_reloc_rva_size = patched_reloc.as_ref().map(|r| (reloc_dir_rva, r.len()));
    let mut tls_cb_reloc_slot_rvas = Vec::new();
    let pkdata_pre_reloc_len = align_up(pkdata.len(), 8);
    let reloc_in_padding = if tls_cb_field_file_off.is_none()
        && let Some(reloc) = patched_reloc.as_ref()
        && !reloc.is_empty()
        && pkdata_pre_reloc_len + reloc.len() <= align_up(pkdata.len(), file_align)
    {
        pkdata.resize(pkdata_pre_reloc_len, 0);
        ext_reloc_rva_size = Some((pkdata_rva + pkdata.len(), reloc.len()));
        pkdata.extend_from_slice(reloc);
        true
    } else {
        false
    };
    let pkdata_vsize_est = if tls_cb_field_file_off.is_some()
        && let Some(rel_buf) = patched_reloc.as_ref()
    {
        let base_len = rel_buf.len();
        let n_cbs = 1 + orig_tls_cbs.len();
        let blk_len = align_up(8 + n_cbs * 2, 4);
        pkdata_pre_reloc_len + base_len + blk_len
    } else {
        pkdata.len()
    };

    let pkmeta_rva = align_up(pkdata_rva + pkdata_vsize_est, section_align);
    // State + eager trim length, then the null-terminated IAT.
    let mut pkmeta = vec![0u8; 8 + (imports.len() + 1) * 8];
    if !lazy {
        put_u32(&mut pkmeta, 4, imp_dir_off.try_into()?);
    }
    if lazy {
        // PkMeta has four (owner, scratch) slots after the lazy counters.
        pkmeta.resize(align_up(192 + chunks.count, 8), 0);
        if config.startup.record {
            // The eager trim length is unused by the lazy stub. A nonzero
            // offset selects an aligned first-touch log after the states.
            let offset = pkmeta.len();
            put_u32(&mut pkmeta, 4, offset.try_into()?);
            pkmeta.resize(align_up(offset + 4 * (chunks.count - 1), 8), 0);
        }
        if tls_cb_field_file_off.is_some()
            && pkmeta.len() % PAGE_SIZE + 8 * (2 + orig_tls_cbs.len()) > PAGE_SIZE
        {
            pkmeta.resize(align_up(pkmeta.len(), PAGE_SIZE), 0);
        }
    }
    for (idx, &rva) in hint_rvas.iter().enumerate() {
        put_u64(&mut pkmeta, 8 + idx * 8, rva);
    }

    let mut new_tls_cb_rva = None;
    if tls_cb_field_file_off.is_some() {
        let cb_off = pkmeta.len();
        new_tls_cb_rva = Some(pkmeta_rva + cb_off);
        let stub_tls_va = image_base + (pkstub_rva + stub_tls_off) as u64;
        tls_cb_reloc_slot_rvas.push(pkmeta_rva + cb_off);
        pkmeta.extend_from_slice(&stub_tls_va.to_le_bytes());
        for (i, &cb) in orig_tls_cbs.iter().enumerate() {
            tls_cb_reloc_slot_rvas.push(pkmeta_rva + cb_off + (1 + i) * 8);
            pkmeta.extend_from_slice(&cb.to_le_bytes());
        }
        pkmeta.extend_from_slice(&0u64.to_le_bytes());
    }

    if let Some(rel_buf) = patched_reloc.as_ref()
        && !tls_cb_reloc_slot_rvas.is_empty()
    {
        pkdata.resize(pkdata_pre_reloc_len, 0);
        let ext_off = pkdata.len();
        pkdata.extend_from_slice(rel_buf);
        let page_rva = tls_cb_reloc_slot_rvas[0] & !0xfffusize;
        let blk_start = pkdata.len();
        pkdata.extend_from_slice(&(page_rva as u32).to_le_bytes());
        pkdata.extend_from_slice(&0u32.to_le_bytes());
        for &slot_rva in &tls_cb_reloc_slot_rvas {
            ensure!(
                (slot_rva & !0xfffusize) == page_rva,
                "TLS callback array spans multiple 4KiB pages"
            );
            let entry = (IMAGE_REL_BASED_DIR64 << 12) | ((slot_rva & 0xfff) as u16);
            pkdata.extend_from_slice(&entry.to_le_bytes());
        }
        while !(pkdata.len() - blk_start).is_multiple_of(4) {
            pkdata.extend_from_slice(&0u16.to_le_bytes());
        }
        let blk_size = (pkdata.len() - blk_start) as u32;
        put_u32(&mut pkdata, blk_start + 4, blk_size);
        ext_reloc_rva_size = Some((pkdata_rva + ext_off, pkdata.len() - ext_off));
    }

    // Patch new KERNEL32.dll IMAGE_IMPORT_DESCRIPTOR.
    put_u32(&mut pkdata, new_desc_off, (pkdata_rva + ilt_off) as u32);
    put_u32(
        &mut pkdata,
        new_desc_off + 12,
        (pkdata_rva + dll_name_off) as u32,
    );
    put_u32(&mut pkdata, new_desc_off + 16, (pkmeta_rva + 8) as u32);

    // Patch StubConfig in .pkstub.
    let mut pkstub = stub.bytes.to_vec();
    let cfg_rva = pkstub_rva + stub.cfg_offset;
    // The single-worker x64 stub reads only the common 36-byte prefix.
    // Keep the field order in sync with PackldStubConfig in stub_common.h.
    let fields = [
        cfg_rva,
        entry_rva,
        pkmeta_rva,
        pkdata_rva,
        payload_size,
        plan.descriptors.len(),
        reloc_count,
    ];
    for (i, value) in fields.into_iter().enumerate() {
        put_u32(&mut pkstub, stub.cfg_offset + 4 * i, u32::try_from(value)?);
    }
    put_u64(&mut pkstub, stub.cfg_offset + 28, image_base);
    if target != Target::WindowsX64 || !plz_direct {
        let extra = [
            u32::try_from(pkdata_rva + relocs_off)?,
            decode_jobs as u32,
            assets.rva,
            assets.len,
            assets.seals.len().try_into()?,
            assets.trim_len,
        ];
        for (i, value) in extra.into_iter().enumerate() {
            put_u32(&mut pkstub, stub.cfg_offset + 36 + 4 * i, value);
        }
    }

    // Build repacked output PE.
    let num_sections = layout.len();
    let new_sec_count = num_sections + 3;
    let new_hdr_end = sec_table_off + new_sec_count * 40;
    let first_data_off = align_up(new_hdr_end.max(size_of_headers), file_align);

    // Each restore descriptor owns a distinct section of the final layout.
    // The worker stub reserves one block cursor per possible PE section.
    if new_sec_count > 96
        || plan.descriptors.len() > num_sections
        || first_data_off > sections[0].virtual_addr
        || pkmeta_rva + pkmeta.len() + section_align > u32::MAX as usize
    {
        return Ok(None);
    }
    // Copy headers, apply patched .reloc & TLS callback pointer before repacking sections.
    let mut src_buf = bytes.to_vec();
    assets.mark(&mut src_buf);
    if let Some(rel_buf) = patched_reloc.as_ref() {
        let rel_off = rva_to_off(&sections, reloc_dir_rva).unwrap();
        if rel_buf.len() > reloc_dir_size {
            return Ok(None);
        }
        src_buf[rel_off..rel_off + reloc_dir_size].fill(0);
        src_buf[rel_off..rel_off + rel_buf.len()].copy_from_slice(rel_buf);
        if let Some(reloc) = layout.iter_mut().find(|s| {
            s.virtual_addr == reloc_dir_rva
                && s.name == *b".reloc\0\0"
                && s.virtual_size == reloc_dir_size
                && s.raw_size >= reloc_dir_size
        }) {
            reloc.raw_size = if reloc_in_padding || tls_cb_field_file_off.is_some() {
                0
            } else {
                align_up(rel_buf.len(), file_align)
            };
        }
    }
    if let Some(off) = tls_cb_field_file_off
        && let Some(new_rva) = new_tls_cb_rva
    {
        put_u64(&mut src_buf, off, image_base + new_rva as u64);
    }

    let mut out = vec![0u8; first_data_off];
    out[..sec_table_off].copy_from_slice(&src_buf[..sec_table_off]);
    let mut sections = layout;
    for (i, s) in sections.iter_mut().enumerate() {
        let off = sec_table_off + 40 * i;
        out[off..off + 40].copy_from_slice(&src_buf[s.header_off..s.header_off + 40]);
        if s.header_off == text.header_off {
            s.raw_size = prefix;
            s.chars = IMAGE_SCN_MEM_READ | IMAGE_SCN_MEM_WRITE | IMAGE_SCN_CNT_INITIALIZED_DATA;
        }
        if s.raw_size == 0 {
            s.chars =
                (s.chars & !IMAGE_SCN_CNT_INITIALIZED_DATA) | IMAGE_SCN_CNT_UNINITIALIZED_DATA;
        }
        s.header_off = off;
        out[off..off + 8].copy_from_slice(&s.name);
        put_u32(&mut out, off + 8, s.virtual_size as u32);
        put_u32(&mut out, off + 12, s.virtual_addr as u32);
        put_u32(&mut out, off + 16, s.raw_size as u32);
        put_u32(&mut out, off + 20, 0);
        put_u32(&mut out, off + 36, s.chars);
    }

    // Repack the remaining file-backed sections in ascending raw_ptr order.
    let mut order: Vec<usize> = (0..num_sections)
        .filter(|&i| sections[i].raw_size > 0)
        .collect();
    order.sort_by_key(|&i| sections[i].raw_ptr);

    let mut moved_ranges: Vec<(usize, usize, usize)> = Vec::new();
    for i in order {
        let s = sections[i];
        let new_ptr = align_up(out.len(), file_align);
        out.resize(new_ptr, 0);
        out.extend_from_slice(&src_buf[s.raw_ptr..s.raw_ptr + s.raw_size]);
        let padded_end = align_up(out.len(), file_align);
        out.resize(padded_end, 0);
        put_u32(&mut out, s.header_off + 20, new_ptr as u32);
        moved_ranges.push((s.raw_ptr, s.raw_ptr + s.raw_size, new_ptr));
    }

    // Rebase IMAGE_DEBUG_DIRECTORY.PointerToRawData entries if they point inside moved sections.
    let (dbg_rva, dbg_size) = dir(6);
    if dbg_rva != 0 && dbg_size >= 28 {
        let mut dbg_off = None;
        for s in &sections {
            if dbg_rva >= s.virtual_addr && dbg_rva < s.virtual_addr + s.raw_size {
                if let Some(&(_, _, new_ptr)) = moved_ranges
                    .iter()
                    .find(|&&(old_s, _, _)| old_s == s.raw_ptr)
                {
                    dbg_off = Some(new_ptr + (dbg_rva - s.virtual_addr));
                }
                break;
            }
        }
        if let Some(off) = dbg_off {
            let count = dbg_size / 28;
            for j in 0..count {
                let ent = off + j * 28;
                if ent + 28 > out.len() {
                    break;
                }
                let raw_ptr = u32_le(&out, ent + 24) as usize;
                if raw_ptr != 0
                    && let Some(&(old_s, _, new_s)) = moved_ranges
                        .iter()
                        .find(|&&(old_s, old_e, _)| raw_ptr >= old_s && raw_ptr < old_e)
                {
                    put_u32(&mut out, ent + 24, (new_s + (raw_ptr - old_s)) as u32);
                }
            }
        }
    }

    // Append .pkstub, .pkdata, .pkmeta.
    let mut append_section = |name: &[u8; 8], rva: usize, data: &[u8], chars: u32, idx: usize| {
        let raw_ptr = align_up(out.len(), file_align);
        out.resize(raw_ptr, 0);
        out.extend_from_slice(data);
        let raw_size = align_up(data.len(), file_align);
        out.resize(raw_ptr + raw_size, 0);

        let hoff = sec_table_off + idx * 40;
        out[hoff..hoff + 8].copy_from_slice(name);
        put_u32(&mut out, hoff + 8, data.len() as u32);
        put_u32(&mut out, hoff + 12, rva as u32);
        put_u32(&mut out, hoff + 16, raw_size as u32);
        put_u32(&mut out, hoff + 20, raw_ptr as u32);
        out[hoff + 24..hoff + 36].fill(0);
        put_u32(&mut out, hoff + 36, chars);
    };

    append_section(
        b".pkstub\0",
        pkstub_rva,
        &pkstub,
        IMAGE_SCN_CNT_CODE | IMAGE_SCN_MEM_READ | IMAGE_SCN_MEM_EXECUTE,
        num_sections,
    );
    append_section(
        b".pkdata\0",
        pkdata_rva,
        &pkdata,
        IMAGE_SCN_CNT_INITIALIZED_DATA | IMAGE_SCN_MEM_READ,
        num_sections + 1,
    );
    append_section(
        b".pkmeta\0",
        pkmeta_rva,
        &pkmeta,
        IMAGE_SCN_CNT_INITIALIZED_DATA | IMAGE_SCN_MEM_READ | IMAGE_SCN_MEM_WRITE,
        num_sections + 2,
    );

    let new_size_of_image = align_up(pkmeta_rva + pkmeta.len(), section_align);
    put_u16(&mut out, coff_off + 2, new_sec_count as u16);
    put_u32(&mut out, opt_off + 16, pkstub_rva as u32);
    put_u32(&mut out, opt_off + 56, new_size_of_image as u32);
    put_u32(&mut out, opt_off + 60, first_data_off as u32);
    put_u32(&mut out, opt_off + 64, 0); // CheckSum

    // Update IMPORT, clear BOUND_IMPORT, keep original IAT directory intact, update BASERELOC if extended.
    put_u32(&mut out, dirs_off + 8, (pkdata_rva + imp_dir_off) as u32);
    put_u32(&mut out, dirs_off + 12, new_imp_dir_size as u32);
    put_u32(&mut out, dirs_off + 11 * 8, 0);
    put_u32(&mut out, dirs_off + 11 * 8 + 4, 0);
    if let Some((rva, size)) = ext_reloc_rva_size {
        put_u32(&mut out, dirs_off + 5 * 8, rva as u32);
        put_u32(&mut out, dirs_off + 5 * 8 + 4, size as u32);
    }

    if out.len() + MIN_SAVING >= bytes.len() {
        return Ok(None);
    }
    let stats = CodeStats {
        lazy: chunks,
        plz_direct,
        bcj_blocks,
        bcj_saved,
        parallel_assets: assets.count,
        raw: plan.descriptors.iter().map(|d| u64::from(d.raw_size)).sum(),
        prefix,
        packed: payload_size as u64,
        saved: (bytes.len() - out.len()) as u64,
        decode_jobs,
        target,
    };
    Ok(Some((out, stats)))
}
