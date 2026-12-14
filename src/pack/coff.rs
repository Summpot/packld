//! Preserve the symbol table, auxiliary records, CodeView, unwind records and
//! relocations in place relative to their section indices. Add one record section.
use super::{Changed, Policy, Stats, Target};
use crate::codec::{Field, SlotStorage};
use anyhow::{Context, Result, ensure};
use object::{
    LittleEndian as LE,
    pe::*,
    pod,
    read::coff::{CoffFile, ImageSymbol as _},
};
use std::{collections::BTreeMap, ops::Range};

const MAX_LITERAL_BYTES: usize = 64 * 1024;

fn field(target: Target, kind: u16) -> Option<Field> {
    match (target, kind) {
        (Target::WindowsX64, IMAGE_REL_AMD64_ADDR64)
        | (Target::WindowsArm64, IMAGE_REL_ARM64_ADDR64) => Some(Field::Address),
        (Target::WindowsX64, IMAGE_REL_AMD64_ADDR32NB)
        | (Target::WindowsArm64, IMAGE_REL_ARM64_ADDR32NB) => Some(Field::Rva),
        (Target::WindowsX64, IMAGE_REL_AMD64_REL32..=IMAGE_REL_AMD64_REL32_5)
        | (Target::WindowsArm64, IMAGE_REL_ARM64_REL32) => Some(Field::Relative32),
        _ => None,
    }
}

/// Keep pointer words and small gaps in literal blocks. Reject the whole
/// contribution if any pointer is misaligned, overlaps, or lies out of bounds.
fn table_ranges(size: usize, offsets: &mut [usize], minimum: usize) -> Option<Vec<Range<usize>>> {
    offsets.sort_unstable();
    let mut tables = Vec::new();
    let mut start = 0;
    let mut covered = 0;
    for &offset in offsets.iter() {
        if !offset.is_multiple_of(8) || offset < start || offset.checked_add(8)? > size {
            return None;
        }
        if offset - start >= 4096 {
            tables.push(start..offset);
            covered += offset - start;
        }
        start = offset + 8;
    }
    if size - start >= 4096 {
        tables.push(start..size);
        covered += size - start;
    }
    (covered >= minimum && size - covered <= MAX_LITERAL_BYTES).then_some(tables)
}

#[derive(Default)]
struct Anchor {
    symbol: Option<u32>,
    aux: Option<usize>,
    selection: u8,
}

fn candidate(sh: &ImageSectionHeader, target: Target, policy: &Policy) -> bool {
    let flags = sh.characteristics.get(LE);
    let required = IMAGE_SCN_CNT_INITIALIZED_DATA | IMAGE_SCN_MEM_READ;
    let allowed = required | IMAGE_SCN_MEM_WRITE | IMAGE_SCN_ALIGN_MASK | IMAGE_SCN_LNK_COMDAT;
    let plain = sh.number_of_relocations.get(LE) == 0;
    let readonly = flags & IMAGE_SCN_MEM_WRITE == 0;
    sh.size_of_raw_data.get(LE) as usize >= policy.section_min(target, readonly)
        && flags & !allowed == 0
        && flags & required == required
        && (plain || (readonly && (policy.gnu || flags & IMAGE_SCN_LNK_COMDAT == 0)))
        && sh.pointer_to_raw_data.get(LE) != 0
}

/// A conservative upper bound from the COFF header table alone. Long names
/// need the string table, so let the full parser decide those cases.
pub(super) fn possible<'a>(
    input: impl object::read::ReadRef<'a>,
    offset: usize,
    size: usize,
    magic: &[u8],
    target: Target,
    policy: &Policy,
) -> bool {
    let Ok((header, _)) = pod::from_bytes::<ImageFileHeader>(magic) else {
        return true;
    };
    let count = usize::from(header.number_of_sections.get(LE));
    if header.size_of_optional_header.get(LE) != 0
        || IMAGE_SIZEOF_FILE_HEADER + count * IMAGE_SIZEOF_SECTION_HEADER > size
    {
        return true;
    }
    let Ok(sections) = input
        .read_slice_at::<ImageSectionHeader>((offset + IMAGE_SIZEOF_FILE_HEADER) as u64, count)
    else {
        return true;
    };
    let mut possible = 0;
    for sh in sections {
        if candidate(sh, target, policy) {
            let n = sh.size_of_raw_data.get(LE) as usize;
            let name = sh.name.split(|b| *b == 0).next().unwrap_or_default();
            if name.starts_with(b"/") || policy.eligible(name, n) {
                possible += n;
                if possible >= policy.min_bytes {
                    return true;
                }
            }
        }
    }
    false
}

pub fn transform(bytes: &[u8], policy: &Policy) -> Result<Option<Changed>> {
    let file = CoffFile::<_, ImageFileHeader>::parse(bytes)?;
    let mut header = *file.coff_header();
    let target = match header.machine.get(LE) {
        IMAGE_FILE_MACHINE_AMD64 => Target::WindowsX64,
        IMAGE_FILE_MACHINE_ARM64 => Target::WindowsArm64,
        _ => return Ok(None),
    };
    let count = header.number_of_sections.get(LE);
    let symbol_offset = header.pointer_to_symbol_table.get(LE) as usize;
    let header_size = IMAGE_SIZEOF_FILE_HEADER + usize::from(count) * IMAGE_SIZEOF_SECTION_HEADER;
    if count >= IMAGE_SYM_SECTION_MAX - 1
        || header.size_of_optional_header.get(LE) != 0
        || symbol_offset < header_size
        || symbol_offset > bytes.len()
    {
        return Ok(None);
    }
    let symbols = file.coff_symbol_table();
    let table = file.coff_section_table();
    let mut selected = BTreeMap::<usize, Anchor>::new();
    let mut possible = 0usize;
    for (index, sh) in table.enumerate() {
        if sh.number_of_linenumbers.get(LE) != 0 || sh.pointer_to_linenumbers.get(LE) != 0 {
            return Ok(None);
        }
        let size = sh.size_of_raw_data.get(LE) as usize;
        if !candidate(sh, target, policy) {
            continue;
        }
        if policy.eligible(sh.name(symbols.strings())?, size) {
            possible += size;
            selected.insert(index.0 - 1, Anchor::default());
        }
    }
    if possible < policy.min_bytes {
        return Ok(None);
    }
    for (idx, symbol) in symbols.iter() {
        if symbol.section_number() <= 0 || symbol.value() != 0 {
            continue;
        }
        let Some(anchor) = selected.get_mut(&(symbol.section_number() as usize - 1)) else {
            continue;
        };
        if symbol.storage_class == IMAGE_SYM_CLASS_STATIC
            && symbol.number_of_aux_symbols == 1
            && symbol.typ() == 0
        {
            anchor.selection = symbols.aux_section(idx)?.selection;
            anchor.symbol = Some(idx.0.try_into()?);
            anchor.aux = Some((idx.0 + 1) * IMAGE_SIZEOF_SYMBOL);
        } else if anchor.symbol.is_none()
            && matches!(
                symbol.storage_class,
                IMAGE_SYM_CLASS_STATIC | IMAGE_SYM_CLASS_EXTERNAL
            )
        {
            anchor.symbol = Some(idx.0.try_into()?);
        }
    }

    let mut headers = table.iter().copied().collect::<Vec<_>>();
    let mut changes = Vec::new();
    let mut stats = Stats::default();
    let mut records = Vec::new();
    let mut relocs = Vec::new();
    let mut aux_edits = Vec::new();
    for (i, anchor) in selected {
        let Some(symbol) = anchor.symbol else {
            continue;
        };
        let sh = &mut headers[i];
        let flags = sh.characteristics.get(LE);
        let comdat = flags & IMAGE_SCN_LNK_COMDAT;
        if comdat != 0 && anchor.selection != IMAGE_COMDAT_SELECT_NODUPLICATES {
            continue;
        }
        let readonly = flags & IMAGE_SCN_MEM_WRITE == 0;
        let raw = sh
            .coff_data(bytes)
            .ok()
            .context("COFF data extends beyond input")?;
        let kind = if target.arm() {
            IMAGE_REL_ARM64_ADDR64
        } else {
            IMAGE_REL_AMD64_ADDR64
        };
        // Keep unresolved MinGW imports with their original data because
        // the toolchain may apply pseudo-relocations during initialization.
        let fixups = sh.coff_relocations(bytes)?;
        if relocs.len() / 10 + fixups.len() + 1 >= 65535 {
            continue;
        }
        let mut sorted = Vec::with_capacity(fixups.len());
        for fixup in fixups {
            let Some(field) = field(target, fixup.typ.get(LE)) else {
                break;
            };
            let target_symbol = symbols.symbol(object::SymbolIndex(
                fixup.symbol_table_index.get(LE) as usize,
            ))?;
            let external = !policy.gnu
                && field != Field::Relative32
                && target_symbol.section_number() == 0
                && target_symbol.storage_class == IMAGE_SYM_CLASS_EXTERNAL
                && target_symbol.value() == 0
                && target_symbol.number_of_aux_symbols == 0;
            if target_symbol.section_number() <= 0 && !external {
                break;
            }
            sorted.push((fixup.virtual_address.get(LE) as usize, field, fixup));
        }
        if sorted.len() != fixups.len() {
            continue;
        }
        sorted.sort_unstable_by_key(|r| r.0);
        let minimum = policy.section_min(target, readonly);
        let saving = policy.min_saving(readonly);
        // Sparse pointers can stay as literals. Small or numerous gaps are
        // cheaper as one stream with a separate array of native fields.
        let tables = if sorted.iter().all(|r| r.1 == Field::Address) {
            let mut offsets: Vec<_> = sorted.iter().map(|r| r.0).collect();
            table_ranges(raw.len(), &mut offsets, minimum)
        } else {
            None
        };
        let mut positions = Vec::with_capacity(sorted.len());
        let record = if let Some(tables) = tables {
            let Some(record) = policy
                .codec
                .record_with_literals(raw, readonly, &tables, saving)?
            else {
                continue;
            };
            for &(offset, _, _) in &sorted {
                positions.push(record.literal_offset(offset)?);
            }
            record.bytes
        } else {
            let fields: Vec<_> = sorted.iter().map(|r| (r.0, r.1)).collect();
            let Some(mut record) = policy.codec.relocated_record(
                raw,
                readonly,
                &fields,
                minimum,
                saving,
                SlotStorage::Coff,
            )?
            else {
                continue;
            };
            positions.extend((0..sorted.len()).map(|n| record.slot_position + n * 8));
            record.bytes.extend_from_slice(&record.slots);
            record.bytes
        };
        let pos = sh.pointer_to_raw_data.get(LE) as usize;
        ensure!(
            pos >= header_size && pos + raw.len() <= symbol_offset,
            "invalid COFF section layout"
        );
        changes.push(pos..pos + raw.len());
        relocs.extend_from_slice(&u32::try_from(records.len())?.to_le_bytes());
        relocs.extend_from_slice(&symbol.to_le_bytes());
        relocs.extend_from_slice(&kind.to_le_bytes());
        for ((_, _, fixup), pos) in sorted.into_iter().zip(positions) {
            let pos = records.len() + pos;
            relocs.extend_from_slice(&u32::try_from(pos)?.to_le_bytes());
            relocs.extend_from_slice(&fixup.symbol_table_index.get(LE).to_le_bytes());
            relocs.extend_from_slice(&fixup.typ.get(LE).to_le_bytes());
        }
        stats.section(target, raw.len(), record.len(), true);
        stats.fixups += fixups.len() as u64;
        records.extend_from_slice(&record);

        let mut alignment = flags & IMAGE_SCN_ALIGN_MASK;
        let mut size = raw.len();
        if readonly {
            size = size.next_multiple_of(4096);
            alignment = alignment.max(IMAGE_SCN_ALIGN_4096BYTES);
        }
        let size = u32::try_from(size)?;
        sh.name = *b".pkldb\0\0";
        sh.pointer_to_raw_data.set(LE, 0);
        sh.pointer_to_relocations.set(LE, 0);
        sh.number_of_relocations.set(LE, 0);
        sh.size_of_raw_data.set(LE, size);
        sh.characteristics.set(
            LE,
            IMAGE_SCN_CNT_UNINITIALIZED_DATA
                | IMAGE_SCN_MEM_READ
                | IMAGE_SCN_MEM_WRITE
                | alignment
                | comdat,
        );
        if let Some(offset) = anchor.aux {
            aux_edits.push((offset, size));
        }
    }
    if !policy.worthwhile(stats.raw, stats.packed) {
        return Ok(None);
    }

    changes.sort_by_key(|r| r.start);
    let mut out = vec![0; header_size + IMAGE_SIZEOF_SECTION_HEADER];
    let mut old = header_size;
    let mut deltas = Vec::new();
    for range in &changes {
        ensure!(old <= range.start, "overlapping COFF sections");
        out.extend_from_slice(&bytes[old..range.start]);
        old = range.end;
        out.resize(out.len().next_multiple_of(4), 0);
        deltas.push((range.end, out.len()));
    }
    out.extend_from_slice(&bytes[old..symbol_offset]);
    let rebase = |offset: u32| -> Result<u32> {
        if offset == 0 {
            return Ok(0);
        }
        let pos = offset as usize;
        let i = deltas.partition_point(|&(end, _)| end <= pos);
        ensure!(
            pos >= header_size
                && pos <= symbol_offset
                && changes.get(i).is_none_or(|r| pos < r.start),
            "COFF data or relocations overlap a packed section"
        );
        let (from, to) = if i == 0 {
            (header_size, header_size + IMAGE_SIZEOF_SECTION_HEADER)
        } else {
            deltas[i - 1]
        };
        Ok(u32::try_from(to + (pos - from))?)
    };
    for sh in &mut headers {
        // Empty contributions may point at the start of the next section.
        let raw = if sh.size_of_raw_data.get(LE) == 0 {
            0
        } else {
            rebase(sh.pointer_to_raw_data.get(LE))?
        };
        let rel = if sh.number_of_relocations.get(LE) == 0 {
            0
        } else {
            rebase(sh.pointer_to_relocations.get(LE))?
        };
        sh.pointer_to_raw_data.set(LE, raw);
        sh.pointer_to_relocations.set(LE, rel);
    }
    let mut storage = ImageSectionHeader {
        name: *b".pkld$m\0",
        ..Default::default()
    };
    storage.characteristics.set(
        LE,
        IMAGE_SCN_CNT_INITIALIZED_DATA | IMAGE_SCN_MEM_READ | IMAGE_SCN_ALIGN_8BYTES,
    );
    out.resize(out.len().next_multiple_of(8), 0);
    storage.pointer_to_raw_data.set(LE, out.len().try_into()?);
    storage.size_of_raw_data.set(LE, records.len().try_into()?);
    out.extend_from_slice(&records);
    storage
        .pointer_to_relocations
        .set(LE, out.len().try_into()?);
    storage
        .number_of_relocations
        .set(LE, (relocs.len() / 10).try_into()?);
    out.extend_from_slice(&relocs);
    headers.push(storage);
    let symbols_start = out.len();
    header
        .pointer_to_symbol_table
        .set(LE, symbols_start.try_into()?);
    header.number_of_sections.set(LE, count + 1);
    if policy.gnu {
        // The GNU PE garbage collector needs a named root. Deliberately do
        // not advertise this private symbol in the archive's lazy index.
        let key = format!(
            "__packld_keep_{}_{}",
            policy.input_index, policy.member_offset
        );
        let n = header.number_of_symbols.get(LE);
        let strs = symbol_offset + n as usize * IMAGE_SIZEOF_SYMBOL;
        let old = u32::from_le_bytes(
            bytes
                .get(strs..strs + 4)
                .context("missing COFF string table")?
                .try_into()?,
        );
        ensure!(
            old >= 4 && strs + old as usize <= bytes.len(),
            "invalid COFF string table"
        );
        let new_len = u32::try_from(old as usize + key.len() + 1)?;
        header
            .number_of_symbols
            .set(LE, n.checked_add(1).context("COFF symbol overflow")?);
        out.extend_from_slice(&bytes[symbol_offset..strs]);
        let mut entry = [0u8; IMAGE_SIZEOF_SYMBOL];
        entry[4..8].copy_from_slice(&old.to_le_bytes());
        entry[12..14].copy_from_slice(&(count + 1).to_le_bytes());
        entry[16] = IMAGE_SYM_CLASS_EXTERNAL;
        out.extend_from_slice(&entry);
        out.extend_from_slice(&new_len.to_le_bytes());
        out.extend_from_slice(&bytes[strs + 4..strs + old as usize]);
        out.extend_from_slice(key.as_bytes());
        out.push(0);
        out.extend_from_slice(&bytes[strs + old as usize..]);
        stats.keep.push(key);
    } else {
        out.extend_from_slice(&bytes[symbol_offset..]);
    }
    for (offset, size) in aux_edits {
        let pos = symbols_start + offset;
        out[pos - IMAGE_SIZEOF_SYMBOL..pos - IMAGE_SIZEOF_SYMBOL + 8]
            .copy_from_slice(b".pkldb\0\0");
        out[pos..pos + 4].copy_from_slice(&size.to_le_bytes());
        out[pos + 4..pos + 6].fill(0);
        out[pos + 8..pos + 12].fill(0);
    }
    out[..IMAGE_SIZEOF_FILE_HEADER].copy_from_slice(pod::bytes_of(&header));
    out[IMAGE_SIZEOF_FILE_HEADER..header_size + IMAGE_SIZEOF_SECTION_HEADER]
        .copy_from_slice(pod::bytes_of_slice(&headers));
    Ok(Some(Changed { bytes: out, stats }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_tables_keep_pointer_words_between_and_around_tables() {
        let n = 512 * 1024;
        let range = |words: &mut [usize]| table_ranges(n, words, 128 * 1024).unwrap();
        assert_eq!(range(&mut []), std::slice::from_ref(&(0..n)));
        assert_eq!(
            range(&mut [n - 8, 8, 0, n - 16]),
            std::slice::from_ref(&(16..n - 16))
        );
        assert_eq!(range(&mut [n - 16]), std::slice::from_ref(&(0..n - 16)));
        assert_eq!(range(&mut [0]), std::slice::from_ref(&(8..n)));
        assert_eq!(range(&mut [n / 2]), [0..n / 2, n / 2 + 8..n]);
        assert_eq!(
            range(&mut [n / 2 + 16, n / 2, 8]),
            [16..n / 2, n / 2 + 24..n]
        );
        assert_eq!(
            table_ranges(131080, &mut [65536], 131072).unwrap(),
            [0..65536, 65544..131080]
        );
        assert!(table_ranges(131080, &mut [65536], 131073).is_none());
        let mut dense = (0..=MAX_LITERAL_BYTES).step_by(8).collect::<Vec<_>>();
        assert!(table_ranges(n, &mut dense, 4096).is_none());
        for mut words in [vec![0, 0], vec![1], vec![n], vec![usize::MAX - 7]] {
            assert!(table_ranges(n, &mut words, 4096).is_none());
        }
        assert!(table_ranges(4104, &mut [0, 4096], 4096).is_none());
    }
}
