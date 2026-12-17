mod block;
mod plz;

use anyhow::{Result, ensure};
pub(crate) use block::{Block, Filter, encode_block, encode_with_history};
use flate2::{Compression, write::ZlibEncoder};
pub(crate) use plz::shared;
use rayon::prelude::*;
use std::{borrow::Cow, io::Write, ops::Range};

const BLOCK: usize = 1 << 20;
pub const HEADER: usize = 24;
const HAS_FIXUPS: u64 = 1 << 62;
// A record has at most u32::MAX / MIN_FIXUP_BYTES slots. The top bit of
// the count selects byte gaps for unaligned Native AOT relative pointers.
const BYTE_GAPS: u32 = 1 << 31;
// In this mode the lower 31 bits hold the unpadded byte count.
// Otherwise the format word is the fixed stride (1, 2 or 4 bytes).
const ULEB_GAPS: u32 = 1 << 31;
// One native 8-byte slot and at least one tagged gap per field.
pub const MIN_FIXUP_BYTES: usize = 9;

/// Low two bits of a tagged gap between fields. Keep in sync with init.c.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Field {
    Address = 0,
    Rva = 1,
    Relative32 = 2,
    Relative64 = 3,
}

impl Field {
    pub fn width(self) -> usize {
        match self {
            Self::Address | Self::Relative64 => 8,
            Self::Rva | Self::Relative32 => 4,
        }
    }
}

/// For interleaved tables, compress a single stream with the fields zeroed
/// out. The native linker writes values into aligned slots, never into that
/// stream. ELF keeps the slots in RELRO, COFF appends them to the record.
pub struct RelocatedRecord {
    pub bytes: Vec<u8>,
    pub slots: Vec<u8>,
    /// Record-relative location of the first inline slot or the ELF PC64
    /// reference to the out-of-line slot array.
    pub slot_position: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SlotStorage {
    Coff,
    ElfRelro,
}

/// Each literal stores its source range and the start of its bytes in the
/// record. Only complete pointer words in these ranges are linker-addressable.
pub struct DataRecord {
    pub bytes: Vec<u8>,
    pub shuffle_saved: usize,
    literals: Vec<(Range<usize>, usize)>,
}

impl DataRecord {
    pub fn literal_offset(&self, position: usize) -> Result<usize> {
        let i = self
            .literals
            .partition_point(|(range, _)| range.end <= position);
        let Some((range, encoded)) = self.literals.get(i) else {
            anyhow::bail!("relocation outside literal data");
        };
        ensure!(
            position.is_multiple_of(8) && position >= range.start && range.end - position >= 8,
            "invalid data relocation offset"
        );
        Ok(encoded + (position - range.start))
    }
}

fn literal_size(data: &[u8]) -> usize {
    if data.is_empty() {
        0
    } else {
        8 + data.len().next_multiple_of(8)
    }
}

fn append_literal(record: &mut DataRecord, input: &[u8], range: Range<usize>) -> Result<()> {
    if !range.is_empty() {
        let data = &input[range.clone()];
        record.literals.push((range, record.bytes.len() + 8));
        let record = &mut record.bytes;
        let size = u32::try_from(data.len())?.to_le_bytes();
        record.extend_from_slice(&size);
        record.extend_from_slice(&size);
        record.extend_from_slice(data);
        record.resize(record.len().next_multiple_of(8), 0);
    }
    Ok(())
}

pub const DECODER_COST: usize = 4096;

pub fn record(
    input: &[u8],
    readonly: bool,
    min_saving: usize,
    shuffle: bool,
) -> Result<Option<DataRecord>> {
    record_with_literals(
        input,
        readonly,
        std::slice::from_ref(&(0..input.len())),
        min_saving,
        shuffle,
    )
}

/// Fields must be sorted in destination order, with their original
/// relocation records permuted the same way. A missed check would turn
/// two overlapping writes into order-dependent initialization.
pub fn relocated_record(
    input: &[u8],
    readonly: bool,
    fields: &[(usize, Field)],
    minimum: usize,
    min_saving: usize,
    storage: SlotStorage,
) -> Result<Option<RelocatedRecord>> {
    let count = fields.len();
    if count == 0 || input.len() > u32::MAX as usize || count > input.len() / MIN_FIXUP_BYTES {
        return Ok(None);
    }
    let byte_gaps = fields.iter().any(|&(offset, _)| !offset.is_multiple_of(4));
    let shift = if byte_gaps { 2 } else { 0 };
    let mut end = 0;
    let mut max_gap = 0;
    let mut uleb_len = 0;
    let mut covered = input.len();
    for &(offset, field) in fields {
        let width = field.width();
        if (field != Field::Relative32 && !offset.is_multiple_of(width))
            || offset < end
            || offset
                .checked_add(width)
                .is_none_or(|end| end > input.len())
        {
            return Ok(None);
        }
        if offset - end > (u32::MAX as usize >> shift) {
            return Ok(None);
        }
        let gap = (offset - end) << shift;
        max_gap = max_gap.max(gap);
        // Tags occupy the low two bits of an aligned gap and cannot
        // change its ULEB128 length. Zero also occupies one byte.
        uleb_len += 1 + (gap | 1).ilog2() as usize / 7;
        end = offset + width;
        covered -= width;
    }
    // Keep direct indexing unless sparse outliers make a variable
    // stream smaller after the native slot array's alignment.
    let stride = match max_gap {
        0..=0xff => 1,
        0x100..=0xffff => 2,
        _ => 4,
    };
    let fixed = (count * stride).next_multiple_of(8);
    let padded = uleb_len.next_multiple_of(8);
    let variable = padded < fixed;
    let format = if variable {
        // count <= u32::MAX / MIN_FIXUP_BYTES and uleb_len < count * 4.
        ULEB_GAPS | uleb_len as u32
    } else {
        stride as u32
    };
    let trailer = 8 + usize::from(storage == SlotStorage::ElfRelro) * 8 + fixed.min(padded);
    let overhead = trailer + count * 8;
    if covered < minimum || input.len().saturating_sub(overhead) <= min_saving {
        return Ok(None);
    }
    // Most RELA fields are already zero. Borrow those tables directly
    // instead of duplicating their entire uncompressed contents.
    let mut masked = Cow::Borrowed(input);
    let mut slots = vec![0; count * 8];
    for (slot, &(offset, field)) in slots.as_chunks_mut::<8>().0.iter_mut().zip(fields) {
        let range = offset..offset + field.width();
        let value = &input[range.clone()];
        // COFF addends are stored in the field itself. ELF RELA carries
        // the addend in the relocation, so its slots start out zeroed.
        if storage == SlotStorage::Coff {
            slot[..value.len()].copy_from_slice(value);
        }
        if value.iter().any(|&b| b != 0) {
            masked.to_mut()[range].fill(0);
        }
    }
    let Some(DataRecord { mut bytes, .. }) = record(
        &masked,
        readonly,
        min_saving.saturating_add(overhead),
        false,
    )?
    else {
        return Ok(None);
    };
    let info = input.len() as u64 | ((readonly as u64) << 63) | HAS_FIXUPS;
    bytes[8..16].copy_from_slice(&info.to_le_bytes());
    let tagged_count = count as u32 | if byte_gaps { BYTE_GAPS } else { 0 };
    bytes.extend_from_slice(&tagged_count.to_le_bytes());
    bytes.extend_from_slice(&format.to_le_bytes());
    let reference = bytes.len();
    if storage == SlotStorage::ElfRelro {
        bytes.extend_from_slice(&0u64.to_le_bytes());
    }
    let mut previous = 0;
    for &(offset, field) in fields {
        let mut tagged = ((offset - previous) as u32) << shift | field as u32;
        if variable {
            while tagged >= 0x80 {
                bytes.push(tagged as u8 | 0x80);
                tagged >>= 7;
            }
            bytes.push(tagged as u8);
        } else {
            bytes.extend_from_slice(&tagged.to_le_bytes()[..stride]);
        }
        previous = offset + field.width();
    }
    bytes.resize(bytes.len().next_multiple_of(8), 0);
    debug_assert_eq!(bytes.len() - reference + 8, trailer);
    let slot_position = if storage == SlotStorage::ElfRelro {
        reference
    } else {
        bytes.len()
    };
    Ok(Some(RelocatedRecord {
        bytes,
        slots,
        slot_position,
    }))
}

/// Partition each table into fixed blocks. Bytes between the tables stay
/// literal so the native linker can resolve their data relocations.
pub fn record_with_literals(
    input: &[u8],
    readonly: bool,
    tables: &[Range<usize>],
    min_saving: usize,
    shuffle: bool,
) -> Result<Option<DataRecord>> {
    let mut blocks = Vec::new();
    let mut cursor = 0;
    let mut total = HEADER;
    for table in tables {
        ensure!(
            cursor <= table.start && table.start < table.end && table.end <= input.len(),
            "invalid data range"
        );
        total += literal_size(&input[cursor..table.start]);
        for (i, block) in input[table.clone()].chunks(BLOCK).enumerate() {
            blocks.push((table.start + i * BLOCK, block));
        }
        cursor = table.end;
    }
    total += literal_size(&input[cursor..]);
    let try_shuffle = shuffle && readonly && input.len().is_multiple_of(4);
    let parts = blocks
        .par_iter()
        .map(|(_, data)| {
            let filter =
                (try_shuffle && data.len() >= 4096).then_some(block::delta_shuffle as Filter);
            encode_block(data, filter)
        })
        .collect::<Vec<_>>();
    total += parts.iter().map(|b| b.span()).sum::<usize>();
    if input.len().saturating_sub(total) <= min_saving {
        return Ok(None);
    }
    let mut record = DataRecord {
        bytes: Vec::with_capacity(total),
        shuffle_saved: parts.iter().map(|b| b.saved).sum(),
        literals: Vec::new(),
    };
    record.bytes.extend_from_slice(&0u64.to_le_bytes());
    record
        .bytes
        .extend_from_slice(&(input.len() as u64 | ((readonly as u64) << 63)).to_le_bytes());
    record
        .bytes
        .extend_from_slice(&((total - HEADER) as u64).to_le_bytes());
    cursor = 0;
    for ((position, block), compressed) in blocks.into_iter().zip(parts) {
        append_literal(&mut record, input, cursor..position)?;
        compressed.append_to(&mut record.bytes);
        cursor = position + block.len();
    }
    append_literal(&mut record, input, cursor..input.len())?;
    debug_assert_eq!(record.bytes.len(), total);
    Ok(Some(record))
}

pub fn dwarf(input: &[u8], alignment: u64) -> Result<Option<Vec<u8>>> {
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::fast());
    enc.write_all(input)?;
    let compressed = enc.finish()?;
    if HEADER + compressed.len() >= input.len() {
        return Ok(None);
    }
    let mut out = Vec::with_capacity(HEADER + compressed.len());
    out.extend_from_slice(&object::elf::ELFCOMPRESS_ZLIB.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&(input.len() as u64).to_le_bytes());
    out.extend_from_slice(&alignment.to_le_bytes());
    out.extend_from_slice(&compressed);
    Ok(Some(out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    fn unpack(record: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let length = u64::from_le_bytes(record[16..24].try_into().unwrap()) as usize;
        let mut src = &record[24..24 + length];
        while !src.is_empty() {
            let c = u32::from_le_bytes(src[..4].try_into().unwrap()) as usize;
            let n = u32::from_le_bytes(src[4..8].try_into().unwrap()) as usize;
            let block = &src[8..8 + c];
            if n == c {
                out.extend_from_slice(block);
            } else {
                out.extend(plz::decompress(block, n));
            }
            src = &src[8 + c.next_multiple_of(8)..];
        }
        out
    }

    #[test]
    fn plz_is_lossless_and_independent_of_jobs() {
        let input = (0..2 * BLOCK + 13)
            .map(|i| (i % 221) as u8)
            .collect::<Vec<_>>();
        let encode = |n| {
            rayon::ThreadPoolBuilder::new()
                .num_threads(n)
                .build()
                .unwrap()
                .install(|| {
                    record(&input, true, DECODER_COST, true)
                        .unwrap()
                        .unwrap()
                        .bytes
                })
        };
        let data = encode(1);
        assert_eq!(data, encode(4));
        assert_eq!(unpack(&data), input);
        assert_eq!(data.len() % 8, 0);
        assert_eq!(data[15], 128);
    }

    #[test]
    fn plz_adapts_to_adjacent_tables_in_one_record() {
        let mut state = 1u32;
        let mut random = || {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state
        };
        let mut input = vec![0x51; 4096];
        input.extend((0..65536).map(|_| (random() % 5) as u8));
        let records = input.len();
        for i in 0..4096 {
            input.extend_from_slice(
                format!("key={i:05} parent={} value={i:05}\n", i % 73).as_bytes(),
            );
        }
        let noise = input.len();
        input.extend((0..8192).map(|_| random() as u8));
        let tables = [0..4096, 4096..records, records..noise, noise..input.len()];
        let record = record_with_literals(&input, true, &tables, 0, false)
            .unwrap()
            .unwrap();
        assert_eq!(unpack(&record.bytes), input);

        let mut blocks = &record.bytes[HEADER..];
        let [constant, alphabet, structured, random] = tables.map(|range| {
            let size = u32::from_le_bytes(blocks[..4].try_into().unwrap()) as usize;
            let raw = u32::from_le_bytes(blocks[4..8].try_into().unwrap()) as usize;
            assert_eq!(raw, range.len());
            let block = &blocks[8..8 + size];
            blocks = &blocks[8 + size.next_multiple_of(8)..];
            block
        });
        assert!(blocks.is_empty());
        assert_eq!(constant, [0x52, 0x51]);
        assert!(plz::direct(alphabet));
        assert!(structured[8] > 0);
        assert_eq!(random, &input[noise..]);
    }

    #[test]
    fn literal_words_survive_native_linking_and_data_decompression() {
        let n = 2 * BLOCK + 64;
        let input = vec![0x29; n + 3];
        let mut record = record_with_literals(
            &input,
            true,
            &[16..BLOCK + 24, BLOCK + 40..n - 16],
            DECODER_COST,
            false,
        )
        .unwrap()
        .unwrap();
        let mut expected = input.clone();
        for (i, pos) in [0, 8, BLOCK + 24, BLOCK + 32, n - 16, n - 8]
            .into_iter()
            .enumerate()
        {
            let word = (0x1122_3344_5566_7788_u64 + i as u64).to_le_bytes();
            let offset = record.literal_offset(pos).unwrap();
            assert_eq!(offset % 8, 0);
            record.bytes[offset..offset + 8].copy_from_slice(&word);
            expected[pos..pos + 8].copy_from_slice(&word);
        }
        for invalid in [1, 16, BLOCK + 16, BLOCK + 40, n - 24, n, usize::MAX] {
            assert!(record.literal_offset(invalid).is_err());
        }
        assert_eq!(unpack(&record.bytes), expected);
    }

    #[test]
    fn tagged_gaps_choose_the_smallest_width_without_losing_tag_bits() {
        let raw = vec![0; 128 * 1024];
        for (gap, width) in [(0, 1), (252, 1), (256, 2), (65532, 2), (65536, 4)] {
            let fields = [(gap, Field::Relative32), (gap + 4, Field::Rva)];
            let record = relocated_record(&raw, true, &fields, 0, 0, SlotStorage::Coff)
                .unwrap()
                .unwrap();
            let blocks = u64::from_le_bytes(record.bytes[16..24].try_into().unwrap());
            let trailer = &record.bytes[HEADER + blocks as usize..];
            assert_eq!(&trailer[..4], &2u32.to_le_bytes());
            assert_eq!(&trailer[4..8], &(width as u32).to_le_bytes());
            assert_eq!(
                &trailer[8..8 + width],
                &((gap | 2) as u32).to_le_bytes()[..width]
            );
            assert_eq!(
                &trailer[8 + width..8 + 2 * width],
                &1u32.to_le_bytes()[..width]
            );
            assert!(trailer[8 + 2 * width..].iter().all(|&b| b == 0));
        }
    }

    #[test]
    fn byte_gaps_preserve_unaligned_relative_pointers_and_aligned_slots() {
        let raw = vec![0; 128 * 1024];
        let fields = [
            (1, Field::Relative32),
            (7, Field::Relative32),
            (16, Field::Address),
        ];
        for storage in [SlotStorage::Coff, SlotStorage::ElfRelro] {
            let record = relocated_record(&raw, true, &fields, 0, 0, storage)
                .unwrap()
                .unwrap();
            let blocks = u64::from_le_bytes(record.bytes[16..24].try_into().unwrap());
            let trailer = &record.bytes[HEADER + blocks as usize..];
            assert_eq!(&trailer[..4], &(BYTE_GAPS | 3).to_le_bytes());
            assert_eq!(&trailer[4..8], &1u32.to_le_bytes());
            let start = 8 + usize::from(storage == SlotStorage::ElfRelro) * 8;
            assert_eq!(&trailer[start..start + 3], &[6, 10, 20]);
            assert_eq!(record.slot_position % 8, 0);
        }
    }

    #[test]
    fn one_large_gap_does_not_widen_all_native_fields() {
        let raw = vec![0; 128 * 1024];
        let fields: Vec<_> = (0..1024)
            .map(|i| (65536 + i * 8, Field::Relative32))
            .collect();
        for storage in [SlotStorage::Coff, SlotStorage::ElfRelro] {
            let record = relocated_record(&raw, true, &fields, 0, 0, storage)
                .unwrap()
                .unwrap();
            let blocks = u64::from_le_bytes(record.bytes[16..24].try_into().unwrap());
            let trailer = &record.bytes[HEADER + blocks as usize..];
            assert_eq!(&trailer[4..8], &(ULEB_GAPS | 1026).to_le_bytes());
            let gaps = &trailer[8 + usize::from(storage == SlotStorage::ElfRelro) * 8..];
            assert_eq!(gaps.len(), 1032);
            assert_eq!(&gaps[..3], &[0x82, 0x80, 0x04]);
            assert!(gaps[3..1026].iter().all(|&b| b == 6));
            assert_eq!(record.slots.len(), fields.len() * 8);
        }
    }

    #[test]
    fn relocated_tables_validate_ranges_and_include_the_whole_slot_budget() {
        let raw = vec![0x54; BLOCK + 8];
        let encode = |fields: &[(usize, Field)], minimum, saving, storage| {
            relocated_record(&raw, true, fields, minimum, saving, storage).unwrap()
        };
        use Field::*;
        for bad in [
            vec![(0, Address), (4, Rva)],
            vec![(8, Relative32), (8, Relative32)],
            vec![(8, Address), (0, Address)],
            vec![(1, Rva)],
            vec![(4, Relative64)],
            vec![(raw.len(), Address)],
            vec![(usize::MAX - 7, Address)],
        ] {
            assert!(encode(&bad, 0, 0, SlotStorage::Coff).is_none());
        }
        let fields = [(0, Address), (BLOCK - 4, Relative32), (BLOCK, Relative64)];
        let covered = raw.len() - 20;
        for storage in [SlotStorage::Coff, SlotStorage::ElfRelro] {
            let record = encode(&fields, covered, 0, storage).unwrap();
            assert_eq!(record.slot_position % 8, 0);
            assert_eq!(record.slots.len(), 24);
            let mut expected = raw.clone();
            expected[..8].fill(0);
            expected[BLOCK - 4..].fill(0);
            assert_eq!(unpack(&record.bytes), expected);
            if storage == SlotStorage::Coff {
                assert_eq!(record.slot_position, record.bytes.len());
                assert_eq!(&record.slots[..12], &[0x54; 12]);
                assert_eq!(&record.slots[12..16], &[0; 4]);
            } else {
                assert_eq!(&record.bytes[record.slot_position..][..8], &[0; 8]);
                assert_eq!(record.slots, [0; 24]);
            }
            let saved = raw.len() - record.bytes.len() - record.slots.len();
            assert!(encode(&fields, covered, saved, storage).is_none());
            assert!(encode(&fields, covered, saved - 1, storage).is_some());
            assert!(encode(&fields, covered + 1, 0, storage).is_none());
        }
    }

    #[test]
    fn dwarf_header_and_round_trip() {
        let raw = vec![13; 17000];
        let data = dwarf(&raw, 16).unwrap().unwrap();
        assert_eq!(&data[..4], &object::elf::ELFCOMPRESS_ZLIB.to_le_bytes());
        assert_eq!(&data[8..16], &(raw.len() as u64).to_le_bytes());
        assert_eq!(&data[16..24], &16u64.to_le_bytes());
        let mut out = vec![];
        flate2::read::ZlibDecoder::new(&data[24..])
            .read_to_end(&mut out)
            .unwrap();
        assert_eq!(out, raw);
    }
}
