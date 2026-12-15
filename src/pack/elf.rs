//! Rewrite only section contents and headers. Existing section and symbol
//! indices, including SHT_GROUP, link-order and relocation references, are stable.
use super::{Changed, Policy, Stats, Target};
use crate::{
    codec::{self, Field, RelocatedRecord, SlotStorage},
    config::{Data, DebugFormat},
};
use anyhow::{Context, Result, ensure};
use object::{
    LittleEndian as LE, SectionIndex,
    elf::*,
    pod,
    read::elf::{ElfFile64, SectionHeader},
};
use std::{borrow::Cow, collections::HashMap};

type Sh = SectionHeader64<LE>;
type Rela = Rela64<LE>;

fn name_offset(names: &mut Vec<u8>, name: &[u8]) -> Result<u32> {
    let offset = u32::try_from(names.len())?;
    names.extend_from_slice(name);
    names.push(0);
    Ok(offset)
}

fn section(name: u32, typ: u32, flags: u32) -> Sh {
    let mut sh = *pod::from_bytes::<Sh>(&[0u8; 64]).unwrap().0;
    sh.sh_name.set(LE, name);
    sh.sh_type.set(LE, typ);
    sh.sh_flags.set(LE, flags.into());
    sh.sh_addralign.set(LE, 8);
    sh
}

struct Candidate {
    index: usize,
    symbol: Option<u32>,
    exposed: bool,
    readonly: bool,
    size: usize,
}

#[derive(Clone, Copy, Default)]
enum Relocations {
    #[default]
    None,
    Rela(usize),
    Unsupported,
}

fn relro(name: &[u8]) -> bool {
    name == b".data.rel.ro" || name.starts_with(b".data.rel.ro.")
}

fn field(target: Target, kind: u32) -> Option<Field> {
    match (target, kind) {
        (Target::LinuxX64, R_X86_64_64) | (Target::LinuxArm64, R_AARCH64_ABS64) => {
            Some(Field::Address)
        }
        (Target::LinuxX64, R_X86_64_PC32) | (Target::LinuxArm64, R_AARCH64_PREL32) => {
            Some(Field::Relative32)
        }
        (Target::LinuxX64, R_X86_64_PC64) | (Target::LinuxArm64, R_AARCH64_PREL64) => {
            Some(Field::Relative64)
        }
        _ => None,
    }
}

fn pc64(out: &mut Vec<u8>, target: Target, offset: usize, symbol: u32, addend: usize) {
    let kind = if target.arm() {
        R_AARCH64_PREL64
    } else {
        R_X86_64_PC64
    };
    let info = (u64::from(symbol) << 32) | u64::from(kind);
    out.extend_from_slice(&(offset as u64).to_le_bytes());
    out.extend_from_slice(&info.to_le_bytes());
    out.extend_from_slice(&(addend as u64).to_le_bytes());
}

struct Asset {
    candidate: Candidate,
    record: RelocatedRecord,
    shuffle_saved: usize,
    fixups: Vec<Rela>,
}

fn encode(
    c: Candidate,
    relocations: Relocations,
    file: &ElfFile64<'_, LE>,
    bytes: &[u8],
    target: Target,
    policy: &Policy,
) -> Result<Option<Asset>> {
    let table = file.elf_section_table();
    let syms = file.elf_symbol_table();
    let raw = table.section(SectionIndex(c.index))?.data(LE, bytes)?;
    let saving = policy.min_saving(c.readonly);
    let mut fixups = Vec::new();
    let mut shuffle_saved = 0;
    let record = match relocations {
        Relocations::Unsupported => return Ok(None),
        Relocations::None => {
            let Some(data) = policy
                .codec
                .record(raw, c.readonly, saving, policy.shuffle)?
            else {
                return Ok(None);
            };
            shuffle_saved = data.shuffle_saved;
            RelocatedRecord {
                bytes: data.bytes,
                slots: vec![],
                slot_position: 0,
            }
        }
        Relocations::Rela(index) => {
            let sh = table.section(SectionIndex(index))?;
            if !c.readonly
                || sh.sh_link.get(LE) as usize != syms.section().0
                || sh.sh_flags.get(LE) & !u64::from(SHF_INFO_LINK) != 0
                || sh.sh_entsize.get(LE) != 24
                || !sh.sh_size.get(LE).is_multiple_of(24)
                || syms.shndx_section().0 != 0
            {
                return Ok(None);
            }
            let entries: &[Rela] = sh.data_as_array(LE, bytes)?;
            if entries.len() > raw.len() / codec::MIN_FIXUP_BYTES {
                return Ok(None);
            }
            fixups.extend_from_slice(entries);
            fixups.sort_unstable_by_key(|r| r.r_offset.get(LE));
            let mut fields = Vec::with_capacity(fixups.len());
            for r in &fixups {
                let Some(field) = field(target, r.r_type(LE, false)) else {
                    return Ok(None);
                };
                let Some(sym) = syms.symbols().get(r.r_sym(LE, false) as usize) else {
                    return Ok(None);
                };
                // Native AOT's dehydrated tables refer to Rhp functions in
                // the static runtime. The native link resolves the PC-relative
                // slots locally, including under the SDK's export script.
                let aot_helper = policy.native_aot
                    && field == Field::Relative32
                    && sym.st_shndx.get(LE) == SHN_UNDEF
                    && sym.st_bind() == STB_GLOBAL
                    && syms.symbol_name(LE, sym)?.starts_with(b"Rhp");
                if !matches!(
                    sym.st_type(),
                    STT_NOTYPE | STT_OBJECT | STT_FUNC | STT_SECTION
                ) || !matches!(sym.st_bind(), STB_LOCAL | STB_GLOBAL)
                    || sym.st_shndx.get(LE) >= SHN_LORESERVE
                    || (sym.st_shndx.get(LE) == SHN_UNDEF
                        && !aot_helper
                        && (sym.st_bind() == STB_LOCAL || field != Field::Address))
                    || (field != Field::Address
                        && policy.shared
                        && !aot_helper
                        && sym.st_bind() != STB_LOCAL
                        && sym.st_visibility() != STV_HIDDEN)
                {
                    return Ok(None);
                }
                fields.push((r.r_offset.get(LE) as usize, field));
            }
            let Some(record) = policy.codec.relocated_record(
                raw,
                true,
                &fields,
                policy.section_min(target, true),
                saving,
                SlotStorage::ElfRelro,
            )?
            else {
                return Ok(None);
            };
            record
        }
    };
    Ok(Some(Asset {
        candidate: c,
        record,
        shuffle_saved,
        fixups,
    }))
}

#[derive(Clone, Copy)]
enum Payload {
    Debug,
    Data { readonly: bool },
}

fn payload(sh: &Sh, target: Target, policy: &Policy) -> Option<Payload> {
    let size = sh.sh_size.get(LE) as usize;
    if sh.sh_type.get(LE) != SHT_PROGBITS || size < 4096 {
        return None;
    }
    let flags = sh.sh_flags.get(LE);
    let readonly = flags & u64::from(SHF_WRITE) == 0;
    if policy.debug != DebugFormat::Off
        && flags & u64::from(SHF_ALLOC | SHF_COMPRESSED | SHF_EXCLUDE) == 0
    {
        Some(Payload::Debug)
    } else if policy.data != Data::Off
        && flags & u64::from(SHF_ALLOC) != 0
        && flags & !u64::from(SHF_ALLOC | SHF_WRITE | SHF_GNU_RETAIN) == 0
        // A .data.rel.ro input is writable until relocation. Its name is
        // available only to the full parser, so use the lower bound here.
        && size >= policy.section_min(target, true)
    {
        Some(Payload::Data { readonly })
    } else {
        None
    }
}

/// Check only fixed-size headers. A possible debug section always needs a
/// complete inspection, even if the data candidates miss the object budget.
pub(super) fn possible<'a>(
    input: impl object::read::ReadRef<'a>,
    offset: usize,
    size: usize,
    target: Target,
    policy: &Policy,
) -> bool {
    let Ok(header) = input.read_at::<FileHeader64<LE>>(offset as u64) else {
        return true;
    };
    let count = header.e_shnum.get(LE) as usize;
    let start = header.e_shoff.get(LE) as usize;
    if count == 0 || header.e_shentsize.get(LE) != 64 || count * 64 > size.saturating_sub(start) {
        return true;
    }
    let Ok(sections) = input.read_slice_at::<Sh>((offset + start) as u64, count) else {
        return true;
    };
    let mut remaining = policy.min_bytes;
    for sh in sections {
        match payload(sh, target, policy) {
            Some(Payload::Debug) => return true,
            Some(Payload::Data { .. }) => {
                remaining = remaining.saturating_sub(sh.sh_size.get(LE) as usize);
                if remaining == 0 {
                    return true;
                }
            }
            None => {}
        }
    }
    false
}

pub fn transform(bytes: &[u8], policy: &Policy) -> Result<Option<Changed>> {
    if bytes.len() < 4096 || (policy.debug == DebugFormat::Off && bytes.len() < policy.min_bytes) {
        return Ok(None);
    }
    let file = ElfFile64::<LE>::parse(bytes)?;
    let mut header = *file.elf_header();
    let target = match header.e_machine.get(LE) {
        EM_X86_64 => Target::LinuxX64,
        EM_AARCH64 => Target::LinuxArm64,
        _ => return Ok(None),
    };
    let table = file.elf_section_table();
    let shstr = usize::from(header.e_shstrndx.get(LE));
    if header.e_phnum.get(LE) != 0
        || header.e_ehsize.get(LE) != 64
        || header.e_shentsize.get(LE) != 64
        || table.len() + 4 >= usize::from(SHN_LORESERVE)
        || shstr == 0
        || shstr >= table.len()
        || header.e_shnum.get(LE) == 0
    {
        return Ok(None);
    }
    let mut debug = vec![];
    let mut candidates = vec![];
    let mut relocated = vec![Relocations::None; table.len()];
    let mut early = false;
    for (idx, sh) in table.enumerate() {
        match sh.sh_type.get(LE) {
            SHT_REL | SHT_RELA | SHT_RELR => {
                if let Some(used) = relocated.get_mut(sh.sh_info.get(LE) as usize) {
                    *used = match (*used, sh.sh_type.get(LE)) {
                        (Relocations::None, SHT_RELA) => Relocations::Rela(idx.0),
                        _ => Relocations::Unsupported,
                    };
                }
            }
            SHT_PREINIT_ARRAY => early = true,
            _ => {}
        }
        let Some(kind) = payload(sh, target, policy) else {
            continue;
        };
        let name = table.section_name(LE, sh)?;
        let size = sh.sh_size.get(LE) as usize;
        match kind {
            Payload::Debug if name.starts_with(b".debug_") && !name.ends_with(b".dwo") => {
                debug.push(idx.0);
            }
            Payload::Data { readonly } => {
                let is_relro = policy.data == Data::Auto && relro(name);
                let readonly = readonly || is_relro;
                if size < policy.section_min(target, readonly)
                    || !(is_relro || policy.eligible(name, size))
                {
                    continue;
                }
                candidates.push(Candidate {
                    index: idx.0,
                    size,
                    symbol: None,
                    exposed: false,
                    readonly,
                });
            }
            _ => {}
        }
    }
    candidates.retain(|c| !matches!(relocated[c.index], Relocations::Unsupported));
    if candidates
        .iter()
        .fold(0usize, |total, c| total.saturating_add(c.size))
        < policy.min_bytes
    {
        candidates.clear();
    }
    let syms = file.elf_symbol_table();
    if !candidates.is_empty() && !early {
        let lookup: HashMap<_, _> = candidates
            .iter()
            .enumerate()
            .map(|(i, c)| (c.index, i))
            .collect();
        for (idx, sym) in syms.enumerate() {
            if sym.st_type() == STT_GNU_IFUNC {
                early = true;
                break;
            }
            let Some(&slot) = lookup.get(&usize::from(sym.st_shndx.get(LE))) else {
                continue;
            };
            let c = &mut candidates[slot];
            let local = sym.st_bind() == STB_LOCAL || sym.st_visibility() == STV_HIDDEN;
            if !local
                && policy.shared
                && !(policy.local_cpu_features
                    && sym.st_bind() == STB_GLOBAL
                    && sym.st_type() == STT_NOTYPE
                    && syms.symbol_name(LE, sym)? == b"g_requiredCpuFeatures")
            {
                c.exposed = true;
            }
            if sym.st_value.get(LE) == 0
                && matches!(sym.st_bind(), STB_LOCAL | STB_GLOBAL)
                && matches!(sym.st_type(), STT_SECTION | STT_OBJECT | STT_NOTYPE)
                && (local || c.symbol.is_none())
            {
                c.symbol = Some(idx.0.try_into()?);
            }
        }
    }
    candidates.retain(|c| !early && c.symbol.is_some() && !c.exposed);
    if debug.is_empty() && candidates.is_empty() {
        return Ok(None);
    }

    let mut headers: Vec<Sh> = table.iter().copied().collect();
    let mut changes = HashMap::<usize, Vec<u8>>::new();
    let mut stats = Stats::default();
    for i in debug {
        let sh = &mut headers[i];
        let raw = sh.data(LE, bytes)?;
        if let Some(compressed) =
            codec::dwarf(raw, sh.sh_addralign.get(LE), policy.debug, policy.codec)?
        {
            stats.section(target, raw.len(), compressed.len(), false);
            sh.sh_flags
                .set(LE, sh.sh_flags.get(LE) | u64::from(SHF_COMPRESSED));
            sh.sh_addralign.set(LE, 8);
            changes.insert(i, compressed);
        }
    }

    let mut assets = Vec::new();
    let mut budget = Stats::default();
    for c in candidates {
        let relocs = relocated[c.index];
        if let Some(asset) = encode(c, relocs, &file, bytes, target, policy)? {
            let packed = asset.record.bytes.len() + asset.record.slots.len();
            budget.section(target, asset.candidate.size, packed, true);
            budget.fixups += asset.fixups.len() as u64;
            budget.shuffle_saved += asset.shuffle_saved as u64;
            assets.push(asset);
        }
    }
    if policy.worthwhile(budget.raw, budget.packed) {
        stats.merge(budget)?;
    } else {
        assets.clear();
    }
    let mut records = Vec::new();
    let mut relas = Vec::new();
    let mut slots = Vec::new();
    let mut slot_relas = Vec::new();
    let mut names = Cow::Borrowed(table.section(SectionIndex(shstr))?.data(LE, bytes)?);
    let mut bss = None;
    for Asset {
        candidate: c,
        record,
        fixups,
        ..
    } in assets
    {
        let sh = &mut headers[c.index];
        pc64(
            &mut relas,
            target,
            records.len(),
            c.symbol.context("missing section symbol")?,
            0,
        );
        if let Relocations::Rela(index) = relocated[c.index] {
            // Keep indices stable, but move the native writes out of the
            // zero-fill destination. The linker's PC64 addend selects this
            // record's slice of the object's slot array.
            changes.insert(index, Vec::new());
            let reference = records.len() + record.slot_position;
            pc64(
                &mut relas,
                target,
                reference,
                syms.len().try_into()?,
                slots.len(),
            );
            for (n, mut fixup) in fixups.into_iter().enumerate() {
                fixup.r_offset.set(LE, (slots.len() + n * 8) as u64);
                slot_relas.extend_from_slice(pod::bytes_of(&fixup));
            }
            slots.extend_from_slice(&record.slots);
        }
        records.extend_from_slice(&record.bytes);

        let align = if !c.readonly {
            1
        } else if target.arm() {
            65536
        } else {
            4096
        };
        let name = match bss {
            Some(name) => name,
            None => *bss.insert(name_offset(names.to_mut(), b".bss.packld")?),
        };
        sh.sh_name.set(LE, name);
        sh.sh_type.set(LE, SHT_NOBITS);
        sh.sh_flags
            .set(LE, sh.sh_flags.get(LE) | u64::from(SHF_WRITE));
        sh.sh_addralign.set(LE, sh.sh_addralign.get(LE).max(align));
        sh.sh_size.set(LE, (c.size as u64).next_multiple_of(align));
    }
    if stats.target.is_none() {
        return Ok(None);
    }
    if !records.is_empty() {
        let index = headers.len();
        headers.push(section(
            name_offset(names.to_mut(), b"packld_assets")?,
            SHT_PROGBITS,
            SHF_ALLOC | SHF_GNU_RETAIN,
        ));
        changes.insert(index, records);
        let mut rel = section(
            name_offset(names.to_mut(), b".relapackld_assets")?,
            SHT_RELA,
            SHF_INFO_LINK,
        );
        rel.sh_info.set(LE, index as u32);
        rel.sh_link.set(LE, syms.section().0.try_into()?);
        rel.sh_entsize.set(LE, 24);
        headers.push(rel);
        changes.insert(index + 1, relas);
        if !slots.is_empty() {
            // Use a hidden anchor at the end of the symbol table. Inserting
            // a local symbol would renumber every existing global reference.
            let strtab = syms.string_section().0;
            let key = format!(
                "__packld_slots_{}_{}",
                policy.input_index, policy.member_offset
            );
            let mut anchor = Sym64::<LE>::default();
            let name = if strtab == shstr {
                name_offset(names.to_mut(), key.as_bytes())?
            } else {
                let mut strings = headers[strtab].data(LE, bytes)?.to_vec();
                let name = name_offset(&mut strings, key.as_bytes())?;
                changes.insert(strtab, strings);
                name
            };
            anchor.st_name.set(LE, name);
            anchor.set_st_info(STB_GLOBAL, STT_OBJECT);
            anchor.st_other = STV_HIDDEN;
            anchor.st_shndx.set(LE, (index + 2).try_into()?);
            anchor.st_size.set(LE, slots.len() as u64);
            let mut symbols = pod::bytes_of_slice(syms.symbols()).to_vec();
            symbols.extend_from_slice(pod::bytes_of(&anchor));
            changes.insert(syms.section().0, symbols);
            headers.push(section(
                name_offset(names.to_mut(), b".data.rel.ro.packld")?,
                SHT_PROGBITS,
                SHF_ALLOC | SHF_WRITE,
            ));
            changes.insert(index + 2, slots);
            rel.sh_name.set(
                LE,
                name_offset(names.to_mut(), b".rela.data.rel.ro.packld")?,
            );
            rel.sh_info.set(LE, (index + 2) as u32);
            headers.push(rel);
            changes.insert(index + 3, slot_relas);
        }
        changes.insert(shstr, names.into_owned());
    }

    let mut out = vec![0u8; 64];
    for (i, sh) in headers.iter_mut().enumerate().skip(1) {
        let align = (sh.sh_addralign.get(LE) as usize).max(1);
        ensure!(
            align.is_power_of_two() && align <= 1 << 24,
            "unsupported ELF alignment {align}"
        );
        if sh.sh_type.get(LE) == SHT_NOBITS {
            sh.sh_offset
                .set(LE, out.len().next_multiple_of(align) as u64);
            continue;
        }
        let contents = match changes.get(&i) {
            Some(data) => data.as_slice(),
            None => sh.data(LE, bytes)?,
        };
        let pos = out.len().next_multiple_of(align);
        ensure!(
            pos + contents.len() <= bytes.len().saturating_mul(2) + 65536,
            "excessive ELF section padding or overlap"
        );
        out.resize(pos, 0);
        sh.sh_offset.set(LE, pos as u64);
        sh.sh_size.set(LE, contents.len() as u64);
        out.extend_from_slice(contents);
    }
    out.resize(out.len().next_multiple_of(8), 0);
    header.e_shoff.set(LE, out.len() as u64);
    header.e_shnum.set(LE, headers.len().try_into()?);
    out.extend_from_slice(pod::bytes_of_slice(&headers));
    out[..64].copy_from_slice(pod::bytes_of(&header));
    Ok(Some(Changed { bytes: out, stats }))
}
