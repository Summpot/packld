//! File-backed ranges used by the PE loader before entry or TLS callbacks.
use super::{PAGE_SIZE, Section, align_up, u32_le, u64_le};
use std::ops::Range;

fn at<'a>(bytes: &'a [u8], sections: &[Section], rva: usize) -> Option<&'a [u8]> {
    let s = sections
        .iter()
        .find(|s| rva >= s.virtual_addr && rva < s.virtual_addr + s.raw_size)?;
    bytes.get(s.raw_ptr + (rva - s.virtual_addr)..s.raw_ptr + s.raw_size)
}

pub(super) struct NativeRanges {
    pub pages: Vec<Range<usize>>,
    pub exact: Vec<Range<usize>>,
}

fn merge(mut ranges: Vec<Range<usize>>) -> Vec<Range<usize>> {
    ranges.sort_unstable_by_key(|r| r.start);
    let mut merged: Vec<Range<usize>> = Vec::new();
    for range in ranges {
        if let Some(prev) = merged.last_mut()
            && range.start <= prev.end
        {
            prev.end = prev.end.max(range.end);
        } else {
            merged.push(range);
        }
    }
    merged
}

pub(super) fn native_ranges(
    bytes: &[u8],
    sections: &[Section],
    image_base: u64,
    dir: impl Fn(usize) -> (usize, usize),
    imports: &[u8],
) -> Option<NativeRanges> {
    let mut native = Vec::new();
    let rva = |va: u64| {
        usize::try_from(va.checked_sub(image_base)?)
            .ok()
            .filter(|&r| r <= u32::MAX as usize)
    };
    let data = |address| at(bytes, sections, address);
    for i in [0, 2, 5, 6, 7, 8, 9, 10, 12, 13] {
        let (start, size) = dir(i);
        if start != 0 {
            native.push(start..start + size.max(1));
        }
    }
    // Delay descriptors may use either RVAs or VAs, with additional
    // bound/unload IATs. Leave the data sections intact in that case.
    if dir(13).0 != 0 {
        return None;
    }
    // The descriptor array moves to .pkdata. Lookup tables, DLL names,
    // IMAGE_IMPORT_BY_NAME records and every loader-written IAT stay put.
    for desc in imports.as_chunks::<20>().0 {
        let dll = u32_le(desc, 12) as usize;
        native.push(dll..dll + data(dll)?.iter().position(|&b| b == 0)? + 1);
        let iat = u32_le(desc, 16) as usize;
        let lookup = match u32_le(desc, 0) {
            0 => iat,
            value => value as usize,
        };
        let mut slots = data(lookup)?.as_chunks::<8>().0.iter();
        let mut size = 0;
        loop {
            let value = u64_le(slots.next()?, 0);
            size += 8;
            if value == 0 {
                break;
            }
            if value >> 63 == 0 {
                let name = u32::try_from(value).ok()? as usize;
                let len = data(name)?.get(2..)?.iter().position(|&b| b == 0)?;
                native.push(name..name + 3 + len);
            }
        }
        native.push(lookup..lookup + size);
        native.push(iat..iat + size);
    }
    let (tls, _) = dir(9);
    if tls != 0 {
        let t = data(tls)?.get(..40)?;
        let (start, end) = (u64_le(t, 0), u64_le(t, 8));
        if start != end {
            if start > end {
                return None;
            }
            native.push(rva(start)?..rva(end)?);
        }
        let index = rva(u64_le(t, 16))?;
        native.push(index..index + 4);
        if u64_le(t, 24) != 0 {
            let callbacks = rva(u64_le(t, 24))?;
            let n = data(callbacks)?
                .as_chunks::<8>()
                .0
                .iter()
                .position(|v| u64_le(v, 0) == 0)?;
            native.push(callbacks..callbacks + 8 * (n + 1));
        }
    }
    let (config, size) = dir(10);
    if config != 0 {
        let c = data(config)?.get(..size)?;
        if size < 4 || u32_le(c, 0) as usize > size || size > 320 {
            return None;
        }
        // PE32+ SecurityCookie, Guard CF/XFG dispatch slots and writable
        // guard pointers. Other nonempty variable-size tables require
        // their own decoders and are left fully native.
        for pos in [40, 80, 96, 128, 160, 176, 192, 200, 208, 224, 240, 248, 264] {
            if pos + 8 <= size && u64_le(c, pos) != 0 {
                return None;
            }
        }
        for pos in [88, 112, 120, 216, 232, 256, 280, 288, 296, 304, 312] {
            if pos + 8 > size || u64_le(c, pos) == 0 {
                continue;
            }
            let addr = rva(u64_le(c, pos))?;
            let length = if pos == 256 {
                let meta = data(addr)?;
                let len = u32_le(meta.get(..4)?, 0) as usize;
                if len < 24 || len > meta.len() {
                    return None;
                }
                for field in [8, 16] {
                    let table = u32_le(meta, field) as usize;
                    let len = u32_le(meta, field + 4) as usize;
                    if len != 0 {
                        native.push(table..table + len);
                    }
                }
                len
            } else {
                8
            };
            native.push(addr..addr + length);
        }
    }
    let (debug, len) = dir(6);
    if debug != 0 {
        for entry in data(debug)?.get(..len)?.as_chunks::<28>().0 {
            let size = u32_le(entry, 16) as usize;
            let address = u32_le(entry, 20) as usize;
            let pointer = u32_le(entry, 24) as usize;
            if address != 0 {
                native.push(address..address + size);
            }
            if pointer != 0 && size != 0 {
                let s = sections
                    .iter()
                    .find(|s| pointer >= s.raw_ptr && pointer + size <= s.raw_ptr + s.raw_size)?;
                let start = s.virtual_addr + (pointer - s.raw_ptr);
                native.push(start..start + size);
            }
        }
    }
    // Loader fields in the zero-filled tail can share a page with the
    // last initialized bytes. Round before intersecting with the raw data.
    let exact = merge(native.clone());
    for range in &mut native {
        range.start &= !(PAGE_SIZE - 1);
        range.end = align_up(range.end, PAGE_SIZE);
    }
    let pages = merge(native);
    Some(NativeRanges { pages, exact })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::pe::{put_u32, put_u64};

    #[test]
    fn preserve_every_page_of_loader_tables_and_indirect_writes() {
        let base = 0x140000000;
        let mut bytes = vec![0u8; 0xc000];
        let section = Section {
            header_off: 0,
            name: *b".rdata\0\0",
            virtual_size: 0xd000,
            virtual_addr: 0x1000,
            raw_size: bytes.len(),
            raw_ptr: 0,
            chars: 0,
        };
        let mut dirs = [(0, 0); 16];
        dirs[12] = (0x1000, 48);
        dirs[0] = (0x3000, 41);
        dirs[2] = (0x4ff0, 50);
        dirs[6] = (0x7100, 28);
        put_u32(&mut bytes, 0x6100 + 16, 20);
        put_u32(&mut bytes, 0x6100 + 20, 0x9000);
        put_u32(&mut bytes, 0x6100 + 24, 0x8000);
        dirs[10] = (0xb000, 320);
        put_u32(&mut bytes, 0xa000, 320);
        put_u64(&mut bytes, 0xa000 + 88, base + 0xcffc);
        let ranges = native_ranges(&bytes, &[section], base, |i| dirs[i], &[]).unwrap();
        assert_eq!(
            ranges.pages,
            [
                0x1000..0x2000,
                0x3000..0x6000,
                0x7000..0x8000,
                0x9000..0xa000,
                0xb000..0xe000,
            ]
        );
        assert!(
            ranges
                .exact
                .iter()
                .any(|r| r.start == 0x1000 && r.end == 0x1030)
        );
        assert!(
            ranges
                .exact
                .iter()
                .any(|r| r.start == 0x4ff0 && r.end == 0x5022)
        );
        dirs[13] = (0x6000, 32);
        assert!(native_ranges(&bytes, &[section], base, |i| dirs[i], &[]).is_none());
    }
}
