//! Preserve the symbol table, auxiliary records, CodeView, unwind records and
//! relocations in place relative to their section indices. Add one record section.
use super::{Changed, Policy, Stats, Target};
use crate::codec::{self, Field, SlotStorage, encoder};
use anyhow::{Context, Result, ensure};
use object::{
    LittleEndian as LE,
    pe::*,
    pod,
    read::coff::{CoffFile, CoffHeader, ImageSymbol as _},
};
use std::{collections::BTreeMap, ops::Range};

const ANON_SIGNATURE: &[u8] = &[0, 0, 0xff, 0xff];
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

// BigObj and short import-library members both start with 00 00 ff ff.
// Check the version and class ID before reading a BigObj machine or count.
pub(super) fn target(bytes: &[u8]) -> Option<Target> {
    let machine = if bytes.starts_with(ANON_SIGNATURE) {
        AnonObjectHeaderBigobj::parse(bytes, &mut 0).ok()?.machine()
    } else {
        u16::from_le_bytes(bytes.get(..2)?.try_into().ok()?)
    };
    match machine {
        IMAGE_FILE_MACHINE_AMD64 => Some(Target::WindowsX64),
        IMAGE_FILE_MACHINE_ARM64 => Some(Target::WindowsArm64),
        _ => None,
    }
}

// Only the file header and symbol stride differ. Keep section selection,
// COMDAT handling, and relocation rewriting identical for both formats.
trait EditableHeader: CoffHeader {
    fn can_append(&self) -> bool;
    fn update(&mut self, symbols_at: u32, symbols: u32);
}

impl EditableHeader for ImageFileHeader {
    fn can_append(&self) -> bool {
        self.size_of_optional_header.get(LE) == 0
            && self.number_of_sections.get(LE) < IMAGE_SYM_SECTION_MAX - 1
    }

    fn update(&mut self, symbols_at: u32, symbols: u32) {
        self.pointer_to_symbol_table.set(LE, symbols_at);
        self.number_of_symbols.set(LE, symbols);
        self.number_of_sections
            .set(LE, self.number_of_sections.get(LE) + 1);
    }
}

impl EditableHeader for AnonObjectHeaderBigobj {
    fn can_append(&self) -> bool {
        // A metadata-bearing object has additional file offsets we cannot move.
        self.flags.get(LE) == 0
            && self.size_of_data.get(LE) == 0
            && self.meta_data_size.get(LE) == 0
            && self.meta_data_offset.get(LE) == 0
            && self.number_of_sections() < i32::MAX as u32
    }

    fn update(&mut self, symbols_at: u32, symbols: u32) {
        self.pointer_to_symbol_table.set(LE, symbols_at);
        self.number_of_symbols.set(LE, symbols);
        self.number_of_sections
            .set(LE, self.number_of_sections() + 1);
    }
}

fn table_layout<H: EditableHeader>(magic: &[u8]) -> Option<(usize, usize)> {
    let (header, _) = pod::from_bytes::<H>(magic).ok()?;
    header
        .can_append()
        .then_some((size_of::<H>(), header.number_of_sections() as usize))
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
    let layout = if magic.starts_with(ANON_SIGNATURE) {
        table_layout::<AnonObjectHeaderBigobj>(magic)
    } else {
        table_layout::<ImageFileHeader>(magic)
    };
    let Some((start, count)) = layout else {
        return false;
    };
    if start + count * IMAGE_SIZEOF_SECTION_HEADER > size {
        return true;
    }
    let Ok(sections) = input.read_slice_at::<ImageSectionHeader>((offset + start) as u64, count)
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

pub fn transform(
    scope: &mut encoder::Scope<'_>,
    bytes: &[u8],
    target: Target,
    policy: &Policy,
) -> Result<Option<Changed>> {
    if bytes.starts_with(ANON_SIGNATURE) {
        rewrite::<AnonObjectHeaderBigobj>(scope, bytes, target, policy)
    } else {
        rewrite::<ImageFileHeader>(scope, bytes, target, policy)
    }
}

struct Section<'a> {
    index: usize,
    symbol: u32,
    aux: Option<usize>,
    raw: &'a [u8],
    readonly: bool,
    sorted: Vec<(usize, Field, &'a ImageRelocation)>,
}

struct SectionRecord {
    bytes: Vec<u8>,
    positions: Vec<usize>,
    shuffle_saved: usize,
}

impl Section<'_> {
    fn compress(
        &self,
        scope: &mut encoder::Scope<'_>,
        target: Target,
        policy: &Policy,
    ) -> Result<Option<SectionRecord>> {
        let mut shuffle_saved = 0;
        let raw = self.raw;
        let readonly = self.readonly;
        let sorted = &self.sorted;
        let minimum = policy.section_min(target, readonly);
        let saving = codec::DECODER_COST;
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
            let Some(record) = codec::record_with_literals(
                scope,
                raw,
                readonly,
                &tables,
                saving,
                policy.shuffle && sorted.is_empty(),
            )?
            else {
                return Ok(None);
            };
            for &(offset, _, _) in sorted {
                positions.push(record.literal_offset(offset)?);
            }
            shuffle_saved = record.shuffle_saved;
            record.bytes
        } else {
            let fields: Vec<_> = sorted.iter().map(|r| (r.0, r.1)).collect();
            let Some(mut record) = codec::relocated_record(
                scope,
                raw,
                readonly,
                &fields,
                minimum,
                saving,
                SlotStorage::Coff,
            )?
            else {
                return Ok(None);
            };
            positions.extend((0..sorted.len()).map(|n| record.slot_position + n * 8));
            record.bytes.extend_from_slice(&record.slots);
            record.bytes
        };
        Ok(Some(SectionRecord {
            bytes: record,
            positions,
            shuffle_saved,
        }))
    }
}

fn rewrite<H: EditableHeader>(
    scope: &mut encoder::Scope<'_>,
    bytes: &[u8],
    target: Target,
    policy: &Policy,
) -> Result<Option<Changed>> {
    // Skip optional headers and BigObj metadata before attempting to parse
    // their offsets as a plain section table.
    if table_layout::<H>(bytes).is_none() {
        return Ok(None);
    }
    let file = CoffFile::<_, H>::parse(bytes)?;
    let mut header = *file.coff_header();
    let count = header.number_of_sections();
    let symbol_size = size_of::<H::ImageSymbol>();
    let symbol_offset = header.pointer_to_symbol_table() as usize;
    let header_size = size_of::<H>() + count as usize * IMAGE_SIZEOF_SECTION_HEADER;
    if symbol_offset < header_size || symbol_offset > bytes.len() {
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
        if symbol.storage_class() == IMAGE_SYM_CLASS_STATIC
            && symbol.number_of_aux_symbols() == 1
            && symbol.typ() == 0
        {
            anchor.selection = symbols.aux_section(idx)?.selection;
            anchor.symbol = Some(idx.0.try_into()?);
            anchor.aux = Some((idx.0 + 1) * symbol_size);
        } else if anchor.symbol.is_none()
            && matches!(
                symbol.storage_class(),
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
    // LINK puts custom uninitialized sections before .rdata, pushing
    // RIP-relative operands outside the BCJ window. LINK and lld-link
    // fold .bss$ contributions into the zero-fill tail of .data instead.
    // Keep the separate output on GNU ld with its own linker script.
    let destination = if policy.gnu {
        *b".pkldb\0\0"
    } else {
        *b".bss$pkd"
    };
    let mut candidates = Vec::new();
    for (i, anchor) in selected {
        let Some(symbol) = anchor.symbol else {
            continue;
        };
        let sh = &headers[i];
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
        // Keep unresolved MinGW imports with their original data because
        // the toolchain may apply pseudo-relocations during initialization.
        let fixups = sh.coff_relocations(bytes)?;
        if fixups.len() + 1 >= 65535 {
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
            // The Native AOT runtime supplies Rhp helpers through its static
            // libraries. MSVC resolves these REL32 slots in the same image.
            let external = !policy.gnu
                && target_symbol.section_number() == 0
                && target_symbol.storage_class() == IMAGE_SYM_CLASS_EXTERNAL
                && target_symbol.value() == 0
                && target_symbol.number_of_aux_symbols() == 0
                && (field != Field::Relative32
                    || (policy.native_aot
                        && target_symbol.name(symbols.strings())?.starts_with(b"Rhp")));
            if target_symbol.section_number() <= 0 && !external {
                break;
            }
            sorted.push((fixup.virtual_address.get(LE) as usize, field, fixup));
        }
        if sorted.len() != fixups.len() {
            continue;
        }
        sorted.sort_unstable_by_key(|r| r.0);
        candidates.push(Section {
            index: i,
            symbol,
            aux: anchor.aux,
            raw,
            readonly,
            sorted,
        });
    }

    // Keep the BTreeMap order through indexed parallel collection. The
    // relocation budget and record offsets depend on earlier acceptances.
    let compressed = encoder::par_map(scope, &candidates, &|scope, c| {
        c.compress(scope, target, policy)
    });
    let kind = if target.arm() {
        IMAGE_REL_ARM64_ADDR64
    } else {
        IMAGE_REL_AMD64_ADDR64
    };
    for (section, result) in candidates.into_iter().zip(compressed) {
        let Section {
            index,
            symbol,
            aux,
            raw,
            readonly,
            sorted,
        } = section;
        if relocs.len() / 10 + sorted.len() + 1 >= 65535 {
            continue;
        }
        let Some(SectionRecord {
            bytes: record,
            positions,
            shuffle_saved,
        }) = result?
        else {
            continue;
        };
        stats.shuffle_saved += shuffle_saved as u64;
        stats.fixups += sorted.len() as u64;
        let sh = &mut headers[index];
        let flags = sh.characteristics.get(LE);
        let comdat = flags & IMAGE_SCN_LNK_COMDAT;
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
        stats.section(target, raw.len(), record.len());
        records.extend_from_slice(&record);

        let mut alignment = flags & IMAGE_SCN_ALIGN_MASK;
        let mut size = raw.len();
        // The PE entry workers need exclusive pages for writable records
        // too, including the last record next to unrelated BSS.
        if readonly || !policy.gnu {
            size = size.next_multiple_of(4096);
            alignment = alignment.max(IMAGE_SCN_ALIGN_4096BYTES);
        }
        let size = u32::try_from(size)?;
        sh.name = destination;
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
        if let Some(offset) = aux {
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
    let n = header.number_of_symbols();
    header.update(
        symbols_start.try_into()?,
        n.checked_add(u32::from(policy.gnu))
            .context("COFF symbol overflow")?,
    );
    if policy.gnu {
        // The GNU PE garbage collector needs a named root. Deliberately do
        // not advertise this private symbol in the archive's lazy index.
        let key = format!(
            "__packld_keep_{}_{}",
            policy.input_index, policy.member_offset
        );
        let strs = symbol_offset + n as usize * symbol_size;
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
        out.extend_from_slice(&bytes[symbol_offset..strs]);
        // External symbol with a long name, zero value and no auxiliaries.
        out.extend_from_slice(&[0; 4]);
        out.extend_from_slice(&old.to_le_bytes());
        out.extend_from_slice(&[0; 4]);
        if H::is_type_bigobj() {
            out.extend_from_slice(&(count + 1).to_le_bytes());
        } else {
            out.extend_from_slice(&u16::try_from(count + 1)?.to_le_bytes());
        }
        out.extend_from_slice(&[0, 0, IMAGE_SYM_CLASS_EXTERNAL, 0]);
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
        out[pos - symbol_size..pos - symbol_size + 8].copy_from_slice(&destination);
        out[pos..pos + 4].copy_from_slice(&size.to_le_bytes());
        out[pos + 4..pos + 6].fill(0);
        out[pos + 8..pos + 12].fill(0);
    }
    out[..size_of::<H>()].copy_from_slice(pod::bytes_of(&header));
    out[size_of::<H>()..header_size + IMAGE_SIZEOF_SECTION_HEADER]
        .copy_from_slice(pod::bytes_of_slice(&headers));
    Ok(Some(Changed { bytes: out, stats }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn independent_sections_keep_order_in_coff_and_bigobj() {
        use crate::{codec::encoder, config::Data};
        const N: usize = 4;
        const LEN: usize = 16 * 1024;
        let policy = Policy {
            shuffle: false,
            min_bytes: N * LEN,
            group_readonly: true,
            data: Data::Auto,
            shared: false,
            native_aot: false,
            local_cpu_features: false,
            gnu: false,
            input_index: 0,
            member_offset: 0,
        };
        for big in [false, true] {
            let (header, stride) = if big {
                (
                    size_of::<AnonObjectHeaderBigobj>(),
                    size_of::<ImageSymbolEx>(),
                )
            } else {
                (size_of::<ImageFileHeader>(), size_of::<ImageSymbol>())
            };
            let data = header + N * IMAGE_SIZEOF_SECTION_HEADER;
            let symbols = data + N * LEN;
            let mut bytes = vec![0; symbols + N * stride];
            if big {
                let (h, _) = pod::from_bytes_mut::<AnonObjectHeaderBigobj>(&mut bytes).unwrap();
                h.sig2.set(LE, u16::MAX);
                h.version.set(LE, 2);
                h.class_id = ANON_OBJECT_HEADER_BIGOBJ_CLASS_ID;
                h.machine.set(LE, IMAGE_FILE_MACHINE_AMD64);
                h.number_of_sections.set(LE, N as u32);
                h.pointer_to_symbol_table.set(LE, symbols as u32);
                h.number_of_symbols.set(LE, N as u32);
            } else {
                let (h, _) = pod::from_bytes_mut::<ImageFileHeader>(&mut bytes).unwrap();
                h.machine.set(LE, IMAGE_FILE_MACHINE_AMD64);
                h.number_of_sections.set(LE, N as u16);
                h.pointer_to_symbol_table.set(LE, symbols as u32);
                h.number_of_symbols.set(LE, N as u32);
            }
            for i in 0..N {
                let at = data + i * LEN;
                let section = header + i * IMAGE_SIZEOF_SECTION_HEADER;
                let (sh, _) =
                    pod::from_bytes_mut::<ImageSectionHeader>(&mut bytes[section..]).unwrap();
                sh.name = *b".rdata\0\0";
                sh.pointer_to_raw_data.set(LE, at as u32);
                sh.size_of_raw_data.set(LE, LEN as u32);
                sh.characteristics
                    .set(LE, IMAGE_SCN_MEM_READ | IMAGE_SCN_CNT_INITIALIZED_DATA);
                // Mix repeats with distinct nonuniform tables so workers
                // also have to build models and reparse real matches.
                let raw = &mut bytes[at..at + LEN];
                if i % 2 == 0 {
                    raw.fill(i as u8 + 1);
                } else {
                    for (j, word) in raw.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                        word.copy_from_slice(&((j * i) as u32).to_le_bytes());
                    }
                }
                let symbol = symbols + i * stride;
                bytes[symbol..symbol + 8].copy_from_slice(b".rdata\0\0");
                bytes[symbol + 12] = i as u8 + 1;
                bytes[symbol + stride - 2] = IMAGE_SYM_CLASS_STATIC;
            }
            bytes.extend(4u32.to_le_bytes());
            let run = |jobs| {
                let pool = encoder::pool(jobs, false);
                let change = transform(&mut pool.scope(), &bytes, Target::WindowsX64, &policy)
                    .unwrap()
                    .unwrap();
                assert_eq!(change.stats.assets, N as u64);
                change.bytes
            };
            let out = run(1);
            assert_eq!(out, run(8));
            let (records, _) = pod::from_bytes::<ImageSectionHeader>(&out[data..]).unwrap();
            let relocations = records.coff_relocations(&*out).unwrap();
            assert_eq!(relocations.len(), N);
            for (i, relocation) in relocations.iter().enumerate() {
                assert_eq!(relocation.symbol_table_index.get(LE), i as u32);
                let start = data + i * LEN;
                let expected = codec::record(
                    &mut encoder::Scope::global(),
                    &bytes[start..start + LEN],
                    true,
                    codec::DECODER_COST,
                    false,
                )
                .unwrap()
                .unwrap();
                let offset = relocation.virtual_address.get(LE) as usize;
                let actual = &records.coff_data(&*out).unwrap()[offset..];
                assert_eq!(
                    &actual[codec::HEADER..expected.bytes.len()],
                    &expected.bytes[codec::HEADER..]
                );
            }
        }
    }

    #[test]
    fn bigobj_keeps_wide_sections_and_symbol_indexes_in_objects_and_archives() {
        use crate::{config::Data, pack};
        use std::io::Write;

        // The section number and the GNU root must both exceed 16 bits.
        const COUNT: usize = 65537;
        const SIZE: usize = 256 * 1024 - 1;
        let data_at = pack::PROBE_BYTES + COUNT * size_of::<ImageSectionHeader>();
        let sym_at = data_at + SIZE + 1;
        let mut bytes = vec![0; sym_at + 2 * size_of::<ImageSymbolEx>()];
        let (header, _) = pod::from_bytes_mut::<AnonObjectHeaderBigobj>(&mut bytes).unwrap();
        header.sig2.set(LE, u16::MAX);
        header.machine.set(LE, IMAGE_FILE_MACHINE_AMD64);
        header.number_of_sections.set(LE, COUNT as u32);
        header.pointer_to_symbol_table.set(LE, sym_at as u32);
        header.number_of_symbols.set(LE, 2);
        // Short imports have the same signature, but not the version and CLSID.
        assert_eq!(Target::detect(pod::bytes_of(header)), None);
        header.version.set(LE, 2);
        assert_eq!(Target::detect(pod::bytes_of(header)), None);
        header.class_id = ANON_OBJECT_HEADER_BIGOBJ_CLASS_ID;
        assert_eq!(
            Target::detect(pod::bytes_of(header)),
            Some(Target::WindowsX64)
        );
        header.machine.set(LE, IMAGE_FILE_MACHINE_ARM64);
        assert_eq!(
            Target::detect(pod::bytes_of(header)),
            Some(Target::WindowsArm64)
        );
        header.machine.set(LE, IMAGE_FILE_MACHINE_AMD64);

        let (section, _) = pod::from_bytes_mut::<ImageSectionHeader>(
            &mut bytes[data_at - IMAGE_SIZEOF_SECTION_HEADER..],
        )
        .unwrap();
        section.name = *b".rdata\0\0";
        section.pointer_to_raw_data.set(LE, data_at as u32);
        section.size_of_raw_data.set(LE, SIZE as u32);
        section.characteristics.set(
            LE,
            IMAGE_SCN_MEM_READ | IMAGE_SCN_CNT_INITIALIZED_DATA | IMAGE_SCN_LNK_COMDAT,
        );
        let (sym, rest) = pod::from_bytes_mut::<ImageSymbolEx>(&mut bytes[sym_at..]).unwrap();
        sym.name = *b".rdata\0\0";
        sym.section_number.set(LE, COUNT as i32);
        sym.storage_class = IMAGE_SYM_CLASS_STATIC;
        sym.number_of_aux_symbols = 1;
        let (aux, _) = pod::from_bytes_mut::<ImageAuxSymbolSection>(rest).unwrap();
        aux.selection = IMAGE_COMDAT_SELECT_NODUPLICATES;
        aux.length.set(LE, SIZE as u32);
        bytes.extend_from_slice(&4u32.to_le_bytes());

        let policy = Policy {
            shuffle: true,
            min_bytes: 128 * 1024,
            group_readonly: true,
            data: Data::Auto,
            shared: false,
            native_aot: false,
            local_cpu_features: false,
            gnu: true,
            input_index: 3,
            member_offset: 0,
        };
        let mut scope = encoder::Scope::global();
        let change = pack::object(&mut scope, &bytes, &policy).unwrap().unwrap();
        assert_eq!(change.stats.assets, 1);
        let file = CoffFile::<_, AnonObjectHeaderBigobj>::parse(&*change.bytes).unwrap();
        assert_eq!(file.coff_header().number_of_sections(), COUNT as u32 + 1);
        let symbols = file.coff_symbol_table();
        let anchor = object::SymbolIndex(0);
        assert_eq!(symbols.symbol(anchor).unwrap().name, *b".pkldb\0\0");
        assert_eq!(
            symbols.aux_section(anchor).unwrap().length.get(LE),
            SIZE as u32 + 1
        );
        let root = symbols.symbol(object::SymbolIndex(2)).unwrap();
        assert_eq!(root.section_number(), COUNT as i32 + 1);
        assert_eq!(root.name(symbols.strings()).unwrap(), b"__packld_keep_3_0");

        let mut archive = b"!<arch>\n".to_vec();
        writeln!(archive, "{:<48}{:<10}\x60", "big.obj/", bytes.len()).unwrap();
        archive.extend_from_slice(&bytes);
        let result = pack::archive::transform(
            &mut scope,
            &*archive,
            &Policy {
                gnu: false,
                ..policy
            },
        )
        .unwrap();
        assert_eq!(result.stats.members, 1);
        assert_eq!(result.stats.assets, 1);

        let (header, _) = pod::from_bytes_mut::<AnonObjectHeaderBigobj>(&mut bytes).unwrap();
        header.meta_data_size.set(LE, 4);
        assert!(pack::object(&mut scope, &bytes, &policy).unwrap().is_none());
    }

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
