//! Let existing PE entry workers decompress the CRT's independent
//! records. Any uncertainty leaves the entire original initializer in charge.
use super::{PAGE_SIZE, Section, u64_le};
use object::pe::{
    IMAGE_SCN_MEM_DISCARDABLE, IMAGE_SCN_MEM_EXECUTE, IMAGE_SCN_MEM_READ, IMAGE_SCN_MEM_SHARED,
    IMAGE_SCN_MEM_WRITE,
};

const MARKER: u64 = 0x3154_4144_4c4b_5000; // runtime/init.c
const READONLY: u64 = 1 << 63;
const HAS_FIXUPS: u64 = 1 << 62;

#[derive(Default)]
pub(super) struct Batch {
    pub rva: u32,
    pub len: u32,
    pub trim_len: u32,
    pub seals: Vec<(u32, u32)>,
    pub count: usize,
    pub raw: usize,
    marker_offset: usize,
}

impl Batch {
    pub fn jobs(&self, image_bytes: usize, cap: usize) -> usize {
        cap.min(((image_bytes + self.raw) / (1 << 20)).max(1))
    }

    pub fn schedule(self, image_bytes: usize, cap: usize) -> (Self, usize) {
        let jobs = self.jobs(image_bytes, cap);
        if jobs == 1 {
            // The serial stub leaves the marker intact for the CRT.
            (Self::default(), 1)
        } else {
            (self, jobs)
        }
    }

    pub fn mark(&self, image: &mut [u8]) {
        if self.count != 0 {
            image[self.marker_offset] |= 1;
        }
    }
}

pub(super) fn find(bytes: &[u8], sections: &[Section], image_base: u64) -> Option<Batch> {
    let section = |name: &[u8; 8]| {
        let mut matches = sections.iter().filter(|s| s.name == *name);
        let found = matches.next()?;
        matches.next().is_none().then_some(found)
    };
    let stream = section(b".pkld\0\0\0")?;
    let output = section(b".data\0\0\0")?;
    let flags = IMAGE_SCN_MEM_READ
        | IMAGE_SCN_MEM_WRITE
        | IMAGE_SCN_MEM_EXECUTE
        | IMAGE_SCN_MEM_DISCARDABLE
        | IMAGE_SCN_MEM_SHARED;
    if stream.chars & flags != IMAGE_SCN_MEM_READ
        || output.chars & flags != IMAGE_SCN_MEM_READ | IMAGE_SCN_MEM_WRITE
        || !output.virtual_addr.is_multiple_of(PAGE_SIZE)
        || stream.virtual_size > stream.raw_size
        || stream.virtual_size < 16
        || !stream.virtual_addr.is_multiple_of(PAGE_SIZE)
    {
        return None;
    }
    let data = bytes.get(stream.raw_ptr..)?.get(..stream.virtual_size)?;
    if u64_le(data, 0) != MARKER || u64_le(data, data.len() - 8) != 0 {
        return None;
    }
    // .bss$pkd shares .data with initialized bytes (which Stage B can
    // restore independently) and ordinary BSS. Only claim zero-fill pages.
    let base = image_base.checked_add(output.virtual_addr as u64)?;
    let lo = base.checked_add(output.raw_size as u64)?;
    let hi = base.checked_add(output.virtual_size as u64)?;
    let records = &data[8..data.len() - 8];
    let mut left = records;
    let mut ranges = Vec::new();
    let mut raw = 0;
    while !left.is_empty() {
        let header = left.get(..24)?;
        let dest = u64_le(header, 0);
        let info = u64_le(header, 8);
        let size = info & !READONLY;
        let len = u64_le(header, 16);
        let end = dest
            .checked_add(size)?
            .checked_next_multiple_of(PAGE_SIZE as u64)?;
        if info & HAS_FIXUPS != 0
            || size == 0
            || dest < lo
            || end > hi
            || !dest.is_multiple_of(PAGE_SIZE as u64)
            || len < 16
            || !len.is_multiple_of(8)
            || len > (left.len() - 24) as u64
        {
            return None;
        }
        ranges.push((dest..end, info & READONLY != 0));
        raw += usize::try_from(size).ok()?;
        left = &left[24 + len as usize..];
    }
    // Link order need not match destination order. Require one owner per
    // page, including the padding after the last byte of each record.
    ranges.sort_unstable_by_key(|(r, _)| r.start);
    let mut seals: Vec<(u32, u32)> = Vec::new();
    let mut next = ranges.first()?.0.start;
    for (range, readonly) in &ranges {
        if range.start != next {
            return None;
        }
        next = range.end;
        if *readonly {
            let start = u32::try_from(range.start - image_base).ok()?;
            let end = u32::try_from(range.end - image_base).ok()?;
            if let Some((rva, len)) = seals.last_mut()
                && *rva + *len == start
            {
                *len = end - *rva;
            } else {
                seals.push((start, end - start));
            }
        }
    }
    if next != hi {
        return None;
    }
    Some(Batch {
        rva: (stream.virtual_addr + 8).try_into().ok()?,
        len: records.len().try_into().ok()?,
        // The section owns the pages containing both sentinels too.
        trim_len: stream
            .virtual_size
            .checked_next_multiple_of(PAGE_SIZE)?
            .try_into()
            .ok()?,
        seals,
        count: ranges.len(),
        raw,
        marker_offset: stream.raw_ptr,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schedule_one_multiblock_record_by_its_restored_size() {
        use crate::codec;
        let base = 0x140000000;
        let mut bytes = MARKER.to_le_bytes().to_vec();
        let mut input = vec![0u8; (3 << 20) + 137];
        for (i, chunk) in input.chunks_mut(1 << 20).enumerate() {
            chunk.fill(i as u8);
        }
        let mut record = codec::record(&codec::encoder::pool(1, false), &input, true, 0, false)
            .unwrap()
            .unwrap()
            .bytes;
        record[..8].copy_from_slice(&(base + 8192u64).to_le_bytes());
        bytes.extend(record);
        bytes.extend([0; 8]);
        let stream = Section {
            header_off: 0,
            name: *b".pkld\0\0\0",
            virtual_addr: 4096,
            virtual_size: bytes.len(),
            raw_ptr: 0,
            raw_size: bytes.len(),
            chars: IMAGE_SCN_MEM_READ,
        };
        let output = Section {
            name: *b".data\0\0\0",
            virtual_addr: 8192,
            virtual_size: input.len().next_multiple_of(PAGE_SIZE),
            raw_size: 0,
            chars: IMAGE_SCN_MEM_READ | IMAGE_SCN_MEM_WRITE,
            ..stream
        };
        for (cap, expected) in [(1, 1), (2, 2), (8, 3)] {
            let batch = find(&bytes, &[stream, output], base).unwrap();
            assert_eq!((batch.count, batch.raw), (1, input.len()));
            let (batch, jobs) = batch.schedule(128 << 10, cap);
            assert_eq!(jobs, expected);
            let mut image = bytes.clone();
            batch.mark(&mut image);
            assert_eq!(image[0], u8::from(cap > 1));
            assert_eq!(batch.seals.len(), usize::from(cap > 1));
        }
    }

    #[test]
    fn only_claim_a_complete_disjoint_stream() {
        let base = 0x140000000;
        let dest = base + 0x2000;
        // Two tiny literal records with a page of isolated storage each.
        let words = [
            MARKER,
            dest,
            READONLY | 8,
            16,
            8 << 32 | 8,
            1,
            dest + 4096,
            READONLY | 8,
            16,
            8 << 32 | 8,
            2,
            0,
        ];
        let encode = |words: &[u64]| {
            words
                .iter()
                .flat_map(|w| w.to_le_bytes())
                .collect::<Vec<_>>()
        };
        let mut image = encode(&words);
        let stream = Section {
            header_off: 0,
            name: *b".pkld\0\0\0",
            virtual_addr: 4096,
            virtual_size: image.len(),
            raw_ptr: 0,
            raw_size: image.len(),
            chars: IMAGE_SCN_MEM_READ,
        };
        let output = Section {
            name: *b".data\0\0\0",
            virtual_addr: 8192,
            virtual_size: 8192,
            raw_size: 0,
            chars: IMAGE_SCN_MEM_READ | IMAGE_SCN_MEM_WRITE,
            ..stream
        };
        let sections = [stream, output];
        let batch = find(&image, &sections, base).unwrap();
        assert_eq!((batch.count, batch.rva, batch.len), (2, 4104, 80));
        assert_eq!(batch.seals, [(8192, 8192)]);
        let shared = Section {
            virtual_addr: 4096,
            virtual_size: 12288,
            raw_size: 512,
            ..output
        };
        let after_data = Section {
            virtual_addr: 16384,
            ..stream
        };
        assert_eq!(
            find(&image, &[shared, after_data], base).unwrap().seals,
            batch.seals
        );
        let overlap = Section {
            raw_size: 4608,
            ..shared
        };
        assert!(find(&image, &[overlap, after_data], base).is_none());
        let extra_page = Section {
            virtual_size: 12288,
            ..output
        };
        assert!(find(&image, &[stream, extra_page], base).is_none());
        let mut hole = words;
        hole[6] = dest + 8192;
        assert!(find(&encode(&hole), &[stream, extra_page], base).is_none());
        assert!(find(&image[..image.len() - 1], &sections, base).is_none());
        assert!(find(&image, &[stream, output, stream], base).is_none());
        for (i, value) in [
            (0, 0),
            (1, dest - 4096),
            (1, dest + 1),
            (2, 0),
            (2, HAS_FIXUPS | 8),
            (2, READONLY | HAS_FIXUPS | 8),
            (2, READONLY | 4097),
            (3, u64::MAX),
            (3, 15),
            (6, dest),
            (6, dest + 8192),
            (11, 1),
        ] {
            let mut invalid = words;
            invalid[i] = value;
            assert!(
                find(&encode(&invalid), &sections, base).is_none(),
                "{i}={value}"
            );
        }
        let mut mixed = words;
        mixed[2] = 8;
        assert_eq!(
            find(&encode(&mixed), &sections, base).unwrap().seals,
            [(12288, 4096)]
        );
        for addr in [dest, dest + 8, dest + 4095] {
            mixed[6] = addr;
            assert!(find(&encode(&mixed), &sections, base).is_none());
        }
        mixed[6] = dest + 4096;
        mixed[7] = 8;
        assert!(
            find(&encode(&mixed), &sections, base)
                .unwrap()
                .seals
                .is_empty()
        );
        batch.mark(&mut image);
        assert_eq!(u64_le(&image, 0), MARKER | 1);
        assert!(find(&image, &sections, base).is_none());
    }

    #[test]
    fn mixed_permissions_merge_in_destination_order() {
        let base = 0x140000000;
        let mut words = vec![MARKER];
        // A 131076-byte writable record occupies 33 pages between two RO runs.
        for page in [35, 1, 2, 36, 0] {
            let info = if page == 2 { 131076 } else { READONLY | 8 };
            let size = info & !READONLY;
            let padded = size.next_multiple_of(8);
            words.extend([
                base + 8192 + page * 4096,
                info,
                8 + padded,
                size << 32 | size,
            ]);
            words.resize(words.len() + padded as usize / 8, 0);
        }
        words.push(0);
        let bytes: Vec<_> = words.into_iter().flat_map(u64::to_le_bytes).collect();
        let stream = Section {
            header_off: 0,
            name: *b".pkld\0\0\0",
            virtual_addr: 40 * 4096,
            virtual_size: bytes.len(),
            raw_ptr: 0,
            raw_size: bytes.len(),
            chars: IMAGE_SCN_MEM_READ,
        };
        let output = Section {
            name: *b".data\0\0\0",
            virtual_addr: 8192,
            virtual_size: 37 * 4096,
            raw_size: 0,
            chars: IMAGE_SCN_MEM_READ | IMAGE_SCN_MEM_WRITE,
            ..stream
        };
        let batch = find(&bytes, &[stream, output], base).unwrap();
        assert_eq!(batch.seals, [(8192, 8192), (37 * 4096, 8192)]);
        assert_eq!(batch.trim_len, 33 * 4096);
    }
}
