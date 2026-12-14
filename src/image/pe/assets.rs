//! Let existing PE entry workers decompress the CRT's independent read-only
//! records. Any uncertainty leaves the entire original initializer in charge.
use super::{PAGE_SIZE, Section, u64_le};
use object::pe::{IMAGE_SCN_MEM_EXECUTE, IMAGE_SCN_MEM_READ, IMAGE_SCN_MEM_WRITE};

const MARKER: u64 = 0x3154_4144_4c4b_5000; // runtime/init.c
const READONLY: u64 = 1 << 63;

#[derive(Default)]
pub(super) struct Batch {
    pub rva: u32,
    pub len: u32,
    pub output_rva: u32,
    pub output_len: u32,
    pub count: usize,
    marker_offset: usize,
}

impl Batch {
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
    let output = section(b".pkldb\0\0")?;
    let rwx = IMAGE_SCN_MEM_READ | IMAGE_SCN_MEM_WRITE | IMAGE_SCN_MEM_EXECUTE;
    if stream.chars & rwx != IMAGE_SCN_MEM_READ
        || output.chars & rwx != IMAGE_SCN_MEM_READ | IMAGE_SCN_MEM_WRITE
        || output.raw_size != 0
        || !output.virtual_size.is_multiple_of(PAGE_SIZE)
        || !output.virtual_addr.is_multiple_of(PAGE_SIZE)
        || stream.virtual_size > stream.raw_size
        || stream.virtual_size < 16
        || !stream.virtual_addr.is_multiple_of(8)
    {
        return None;
    }
    let data = bytes.get(stream.raw_ptr..)?.get(..stream.virtual_size)?;
    if u64_le(data, 0) != MARKER || u64_le(data, data.len() - 8) != 0 {
        return None;
    }
    let lo = image_base.checked_add(output.virtual_addr as u64)?;
    let hi = lo.checked_add(output.virtual_size as u64)?;
    let records = &data[8..data.len() - 8];
    let mut left = records;
    let mut ranges = Vec::new();
    while !left.is_empty() {
        let header = left.get(..24)?;
        let dest = u64_le(header, 0);
        let size = u64_le(header, 8).checked_sub(READONLY)?;
        let len = u64_le(header, 16);
        let end = dest
            .checked_add(size)?
            .checked_next_multiple_of(PAGE_SIZE as u64)?;
        // A valid range in this 32-bit section also rules out HAS_FIXUPS.
        if size == 0
            || dest < lo
            || end > hi
            || !dest.is_multiple_of(PAGE_SIZE as u64)
            || len < 16
            || !len.is_multiple_of(8)
            || len > (left.len() - 24) as u64
        {
            return None;
        }
        ranges.push(dest..end);
        left = &left[24 + len as usize..];
    }
    // Each page must have a single owner. Check the final linked addresses
    // before sealing the complete output section with one VirtualProtect.
    ranges.sort_unstable_by_key(|r| r.start);
    if ranges.len() < 2
        || ranges.first()?.start != lo
        || ranges.last()?.end != hi
        || ranges.windows(2).any(|w| w[0].end != w[1].start)
    {
        return None;
    }
    Some(Batch {
        rva: (stream.virtual_addr + 8).try_into().ok()?,
        len: records.len().try_into().ok()?,
        output_rva: output.virtual_addr.try_into().ok()?,
        output_len: output.virtual_size.try_into().ok()?,
        count: ranges.len(),
        marker_offset: stream.raw_ptr,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_claim_a_complete_disjoint_readonly_stream() {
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
            name: *b".pkldb\0\0",
            virtual_addr: 8192,
            virtual_size: 8192,
            raw_size: 0,
            chars: IMAGE_SCN_MEM_READ | IMAGE_SCN_MEM_WRITE,
            ..stream
        };
        let sections = [stream, output];
        let batch = find(&image, &sections, base).unwrap();
        assert_eq!((batch.count, batch.rva, batch.len), (2, 4104, 80));
        assert_eq!((batch.output_rva, batch.output_len), (8192, 8192));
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
            (2, 8),
            (2, READONLY | (1 << 62) | 8),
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
        batch.mark(&mut image);
        assert_eq!(u64_le(&image, 0), MARKER | 1);
        assert!(find(&image, &sections, base).is_none());
    }
}
