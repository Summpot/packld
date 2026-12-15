//! Determine the end of the native prefix required by the ELF loader.
//! All addresses here are original link-time VAs, not file offsets.
use super::{Phdr, Target, u64_le};
use object::{LittleEndian as LE, elf::*, read::elf::ElfFile64};

// Not named in object 0.38's dynamic-tag constants.
const DT_RELRSZ: u32 = 35;
const DT_RELR: u32 = 36;
const DT_RELRENT: u32 = 37;

#[derive(Default, Clone, Copy)]
struct Table {
    address: usize,
    length: usize,
    entry: usize,
}

impl Table {
    fn contents<'a>(self, bytes: &'a [u8], loads: &[Phdr], width: usize) -> Option<&'a [u8]> {
        if self.length == 0 {
            return (self.address == 0).then_some(&[]);
        }
        if self.address == 0 || self.entry != width || !self.length.is_multiple_of(width) {
            return None;
        }
        at(bytes, loads, self.address, self.length)
    }
}

fn at<'a>(bytes: &'a [u8], loads: &[Phdr], address: usize, size: usize) -> Option<&'a [u8]> {
    let end = address.checked_add(size)?;
    let p = loads
        .iter()
        .find(|p| address >= p.vaddr && end <= p.vaddr + p.filesz)?;
    let start = p.offset + (address - p.vaddr);
    bytes.get(start..start.checked_add(size)?)
}

#[derive(Default)]
pub(super) struct Required {
    pub end: usize,
    pub init: Option<usize>,
    pub first_init: Option<usize>,
    pub preinit: Option<usize>,
}

impl Required {
    fn keep(&mut self, segment: Phdr, start: usize, length: usize) -> Option<()> {
        let end = start.checked_add(length)?;
        if start < segment.vaddr + segment.memsz && end > segment.vaddr && length != 0 {
            self.end = self.end.max(end);
        }
        Some(())
    }
}

// The low bit distinguishes an explicit address from a bitmap over the next
// 63 pointer-sized words. A bitmap advances the cursor even if it is empty.
fn relr(bytes: &[u8], mut visit: impl FnMut(usize) -> Option<()>) -> Option<()> {
    let mut cursor: Option<usize> = None;
    let (words, tail) = bytes.as_chunks::<8>();
    if !tail.is_empty() {
        return None;
    }
    for word in words {
        let value = u64_le(word, 0);
        if value & 1 == 0 {
            let address = value as usize;
            visit(address)?;
            cursor = Some(address.checked_add(8)?);
        } else {
            let base = cursor?;
            let next = base.checked_add(63 * 8)?;
            let mut mask = value >> 1;
            while mask != 0 {
                visit(base + mask.trailing_zeros() as usize * 8)?;
                mask &= mask - 1;
            }
            cursor = Some(next);
        }
    }
    Some(())
}

pub(super) fn scan(
    bytes: &[u8],
    loads: &[Phdr],
    segment: Phdr,
    dynamic: Phdr,
    target: Target,
    library: bool,
) -> Option<Required> {
    let mut required = Required::default();
    let mut rela = Table::default();
    let mut rel = Table::default();
    let mut packed = Table::default();
    let mut plt = Table::default();
    let mut preinit = 0;
    let mut preinit_size = 0;
    let mut init_array = 0;
    let mut init_size = 0;
    let mut metadata = Vec::new();
    let mut symtab = false;
    let mut seen = 0u64;
    let mut terminated = false;
    let data = bytes.get(dynamic.offset..dynamic.offset.checked_add(dynamic.filesz)?)?;
    let (entries, tail) = data.as_chunks::<16>();
    if !tail.is_empty() {
        return None;
    }
    for entry in entries {
        let tag = u32::try_from(u64_le(entry, 0)).ok()?;
        let value = u64_le(entry, 8) as usize;
        match tag {
            DT_NULL => {
                terminated = true;
                break;
            }
            DT_INIT => required.init = Some(value),
            DT_INIT_ARRAY if library => init_array = value,
            DT_INIT_ARRAYSZ if library => init_size = value,
            DT_PREINIT_ARRAY => preinit = value,
            DT_PREINIT_ARRAYSZ => preinit_size = value,
            DT_RELA => rela.address = value,
            DT_RELASZ => rela.length = value,
            DT_RELAENT => rela.entry = value,
            DT_REL => rel.address = value,
            DT_RELSZ => rel.length = value,
            DT_RELENT => rel.entry = value,
            DT_RELR => packed.address = value,
            DT_RELRSZ => packed.length = value,
            DT_RELRENT => packed.entry = value,
            DT_JMPREL => plt.address = value,
            DT_PLTRELSZ => plt.length = value,
            DT_PLTREL => {
                plt.entry = match u32::try_from(value).ok()? {
                    DT_RELA => 24,
                    DT_REL => 16,
                    _ => return None,
                }
            }
            // Android packed relocations or GNU prelink conflicts need
            // different decoders. Never treat them as an empty table.
            0x6000_000f..=0x6000_0012 | 0x6fff_e000..=0x6fff_e003 | DT_GNU_CONFLICT => return None,
            DT_HASH | DT_STRTAB | DT_SYMTAB | DT_GNU_HASH | DT_VERSYM | DT_VERNEED | DT_VERDEF
            | DT_PLTGOT => {
                symtab |= tag == DT_SYMTAB;
                if value >= segment.vaddr && value < segment.vaddr + segment.memsz {
                    metadata.push(value);
                }
            }
            _ => continue,
        }
        // Only the singleton tags handled above reach this point. Repeated
        // DT_NEEDED entries, for example, are legal and bypass this check.
        if tag <= DT_RELRENT {
            let bit = 1u64 << tag;
            if seen & bit != 0 {
                return None;
            }
            seen |= bit;
        }
    }
    if !terminated {
        return None;
    }
    if symtab || !metadata.is_empty() {
        let file = ElfFile64::<LE>::parse(bytes).ok()?;
        let symbols = file.elf_dynamic_symbol_table().symbols();
        // Exported IFUNCs can be resolved on behalf of a dependency even
        // without an IRELATIVE relocation in the executable itself.
        if symtab
            && (symbols.is_empty()
                || symbols
                    .iter()
                    .any(|s| s.st_type() == STT_GNU_IFUNC && s.st_shndx.get(LE) != SHN_UNDEF))
        {
            return None;
        }
        // A hash, string or version table can span many pages in a combined
        // RX segment. Require the actual section bounds in that case.
        for address in metadata {
            let section = file.elf_section_table().iter().find(|sh| {
                sh.sh_flags.get(LE) & u64::from(SHF_ALLOC) != 0
                    && (address as u64)
                        .checked_sub(sh.sh_addr.get(LE))
                        .is_some_and(|offset| offset < sh.sh_size.get(LE))
            })?;
            required.keep(
                segment,
                section.sh_addr.get(LE) as usize,
                section.sh_size.get(LE) as usize,
            )?;
        }
    }
    if preinit != 0 || preinit_size != 0 {
        if preinit == 0 || preinit_size != 8 {
            return None;
        }
        required.preinit = Some(u64_le(at(bytes, loads, preinit, 8)?, 0) as usize);
        required.keep(segment, preinit, 8)?;
    }
    // Without DT_INIT the first constructor must be our own. Resolve its
    // actual pointer, including LLD's zero slot with an explicit RELA addend.
    if required.init.is_some() {
        init_array = 0;
    } else if init_array != 0 || init_size != 0 {
        if init_array == 0 || init_size == 0 || !init_size.is_multiple_of(8) {
            return None;
        }
        at(bytes, loads, init_array, init_size)?;
        required.keep(segment, init_array, init_size)?;
    }
    let (relative, irelative, copy, tlsdesc) = if target.arm() {
        (
            R_AARCH64_RELATIVE,
            R_AARCH64_IRELATIVE,
            R_AARCH64_COPY,
            R_AARCH64_TLSDESC,
        )
    } else {
        (
            R_X86_64_RELATIVE,
            R_X86_64_IRELATIVE,
            R_X86_64_COPY,
            R_X86_64_TLSDESC,
        )
    };
    for (table, width) in [(rela, 24), (rel, 16), (plt, plt.entry)] {
        if table.address == 0 && table.length == 0 {
            continue;
        }
        if width == 0 {
            return None;
        }
        let body = table.contents(bytes, loads, width)?;
        required.keep(segment, table.address, table.length)?;
        for r in body.chunks_exact(width) {
            let site = u64_le(r, 0) as usize;
            let kind = u64_le(r, 8) as u32;
            if kind == 0 {
                continue;
            }
            // A resolver may call arbitrary code before e_entry. Merely
            // keeping the page containing its first instruction is unsafe.
            if kind == irelative {
                return None;
            }
            if kind == copy && site < segment.vaddr + segment.memsz {
                return None;
            }
            if preinit != 0 && site == preinit {
                if kind != relative {
                    return None;
                }
                if width == 24 {
                    required.preinit = Some(u64_le(r, 16) as usize);
                }
            }
            if init_array != 0 && site == init_array {
                if kind != relative || required.first_init.is_some() {
                    return None;
                }
                required.first_init = Some(if width == 24 {
                    u64_le(r, 16)
                } else {
                    u64_le(at(bytes, loads, site, 8)?, 0)
                } as usize);
            }
            required.keep(segment, site, if kind == tlsdesc { 16 } else { 8 })?;
        }
    }
    let data = packed.contents(bytes, loads, 8)?;
    required.keep(segment, packed.address, packed.length)?;
    relr(data, |site| {
        if init_array != 0 && site == init_array {
            if required.first_init.is_some() {
                return None;
            }
            required.first_init = Some(u64_le(at(bytes, loads, site, 8)?, 0) as usize);
        }
        required.keep(segment, site, 8)
    })?;
    Some(required)
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: usize = 0x4000;
    const TABLE: usize = BASE + 0x300;

    fn inspect(tags: &[(u32, usize)], words: &[u64]) -> Option<Required> {
        let mut bytes = vec![0; 0x8000];
        for (entry, &(tag, value)) in bytes.as_chunks_mut::<16>().0.iter_mut().zip(tags) {
            entry[..8].copy_from_slice(&u64::from(tag).to_le_bytes());
            entry[8..].copy_from_slice(&(value as u64).to_le_bytes());
        }
        for (slot, value) in bytes[0x300..].as_chunks_mut::<8>().0.iter_mut().zip(words) {
            *slot = value.to_le_bytes();
        }
        let segment = Phdr {
            off: 0,
            typ: PT_LOAD,
            flags: PF_R | PF_X,
            offset: 0,
            vaddr: BASE,
            filesz: bytes.len(),
            memsz: bytes.len(),
            align: 4096,
        };
        let dynamic = Phdr {
            typ: PT_DYNAMIC,
            filesz: (tags.len() + 1) * 16,
            ..segment
        };
        scan(&bytes, &[segment], segment, dynamic, Target::LinuxX64, true)
    }

    #[test]
    fn only_the_first_library_constructor_can_restore_code_without_dt_init() {
        let mut tags = vec![
            (DT_INIT_ARRAY, TABLE + 24),
            (DT_INIT_ARRAYSZ, 16),
            (DT_RELA, TABLE),
            (DT_RELASZ, 24),
            (DT_RELAENT, 24),
        ];
        let mut words = [
            (TABLE + 24) as u64,
            u64::from(R_X86_64_RELATIVE),
            0x5670,
            0,
            0,
        ];
        assert_eq!(inspect(&tags, &words).unwrap().first_init, Some(0x5670));
        words[0] += 8;
        assert_eq!(inspect(&tags, &words).unwrap().first_init, None);
        words[0] -= 8;
        words[1] = u64::from(R_X86_64_GLOB_DAT);
        assert!(inspect(&tags, &words).is_none());
        tags.push((DT_INIT, 0x5100));
        let req = inspect(&tags, &words).unwrap();
        assert_eq!((req.init, req.first_init), (Some(0x5100), None));
        let packed = [
            (DT_INIT_ARRAY, TABLE + 8),
            (DT_INIT_ARRAYSZ, 8),
            (DT_RELR, TABLE),
            (DT_RELRSZ, 8),
            (DT_RELRENT, 8),
        ];
        assert_eq!(
            inspect(&packed, &[(TABLE + 8) as u64, 0x5220])
                .unwrap()
                .first_init,
            Some(0x5220)
        );
    }

    #[test]
    fn preserve_whole_writes_including_the_page_after_a_straddling_field() {
        let rela = [(DT_RELA, TABLE), (DT_RELASZ, 24), (DT_RELAENT, 24)];
        let rel = [(DT_REL, TABLE), (DT_RELSZ, 16), (DT_RELENT, 16)];
        let plt = [
            (DT_JMPREL, TABLE),
            (DT_PLTRELSZ, 24),
            (DT_PLTREL, DT_RELA as usize),
        ];
        let words = [0x6ffc, u64::from(R_X86_64_RELATIVE), 0];
        for tags in [rela, rel, plt] {
            let req = inspect(&tags, &words).unwrap();
            assert_eq!(req.end, 0x7004);
            assert_eq!(req.end.next_multiple_of(4096), 0x8000);
        }
        let packed = [(DT_RELR, TABLE), (DT_RELRSZ, 16), (DT_RELRENT, 8)];
        assert_eq!(inspect(&packed, &[0x6ff8, 3]).unwrap().end, 0x7008);
        assert!(inspect(&packed, &[3, 1]).is_none());
        let resolver = [0x9000, u64::from(R_X86_64_IRELATIVE), 0x5010];
        assert!(inspect(&rela, &resolver).is_none());
    }

    #[test]
    fn reject_ambiguous_or_incomplete_tables_before_transforming_the_image() {
        for bad in [
            vec![(DT_RELR, TABLE), (DT_RELRSZ, 8)],
            vec![(DT_RELR, TABLE), (DT_RELRSZ, 9), (DT_RELRENT, 8)],
            vec![(DT_RELR, TABLE), (DT_RELRSZ, 8), (DT_RELRENT, 16)],
            vec![(DT_RELA, usize::MAX), (DT_RELASZ, 24), (DT_RELAENT, 24)],
            vec![(DT_RELA, BASE + 0x7ff8), (DT_RELASZ, 24), (DT_RELAENT, 24)],
            vec![(DT_REL, TABLE), (DT_RELSZ, 15), (DT_RELENT, 16)],
            vec![
                (DT_REL, TABLE),
                (DT_REL, TABLE),
                (DT_RELSZ, 16),
                (DT_RELENT, 16),
            ],
            vec![(DT_JMPREL, TABLE), (DT_PLTRELSZ, 24)],
            vec![(DT_PREINIT_ARRAY, TABLE), (DT_PREINIT_ARRAYSZ, 16)],
            vec![(DT_INIT_ARRAY, TABLE), (DT_INIT_ARRAYSZ, 1)],
            vec![(DT_INIT_ARRAYSZ, 8)],
            vec![(0x6000_0011, TABLE)],
        ] {
            assert!(inspect(&bad, &[0x6000]).is_none(), "{bad:?}");
        }
    }

    #[test]
    fn relr_bitmaps_advance_by_63_words_and_reject_missing_or_wrapping_bases() {
        let decode = |words: &[u64]| {
            let bytes = words
                .iter()
                .flat_map(|n| n.to_le_bytes())
                .collect::<Vec<_>>();
            let mut addresses = Vec::new();
            relr(&bytes, |address| {
                addresses.push(address);
                Some(())
            })?;
            Some(addresses)
        };
        assert_eq!(
            decode(&[0x2000, 3 | (1 << 63), 1, 5, 0x4000]).unwrap(),
            [0x2000, 0x2008, 0x21f8, 0x2400, 0x4000]
        );
        assert_eq!(decode(&[3]), None);
        assert_eq!(decode(&[u64::MAX - 1]), None);
        assert_eq!(decode(&[u64::MAX - 15, 1]), None);
    }
}
