use super::*;

const LOAD: usize = 64;
const EXTRA: usize = LOAD + 56;
const LEN: usize = 0x60000;

// Synthetic file with one zero-filled RX load and an extra program header.
// No machine instructions are needed to test the mapping and file layout.
fn image(machine: u16, page: usize) -> Vec<u8> {
    let mut bytes = vec![0; LEN];
    bytes[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
    for (off, value) in [(16, ET_DYN), (18, machine), (52, 64), (54, 56), (56, 2)] {
        bytes[off..off + 2].copy_from_slice(&value.to_le_bytes());
    }
    put_u32(&mut bytes, 20, 1);
    put_u64(&mut bytes, 24, 0x1900);
    put_u64(&mut bytes, 32, LOAD as u64);
    put_u32(&mut bytes, LOAD, PT_LOAD);
    put_u32(&mut bytes, LOAD + 4, PF_R | PF_X);
    put_u64(&mut bytes, LOAD + 32, LEN as u64);
    put_u64(&mut bytes, LOAD + 40, LEN as u64);
    put_u64(&mut bytes, LOAD + 48, page as u64);
    bytes
}

#[test]
fn zero_entry_needs_an_identifiable_shared_library_initializer() {
    let mut bytes = image(EM_X86_64, 4096);
    put_u64(&mut bytes, 24, 0);
    let skipped = |image: &[u8]| {
        pack(image, Codec::Zstd(3), true, 0, Bcj::Auto)
            .unwrap()
            .is_none()
    };
    assert!(skipped(&bytes));
    put_u32(&mut bytes, EXTRA, PT_DYNAMIC);
    for offset in [8, 16] {
        put_u64(&mut bytes, EXTRA + offset, 0x200);
    }
    for offset in [32, 40] {
        put_u64(&mut bytes, EXTRA + offset, 48);
    }
    assert!(skipped(&bytes));
    put_u64(&mut bytes, 0x200, DT_INIT.into());
    put_u64(&mut bytes, 0x208, 0x1500);
    assert!(skipped(&bytes));
    bytes[16..18].copy_from_slice(&ET_EXEC.to_le_bytes());
    assert!(skipped(&bytes));
}

#[test]
fn requested_prefix_is_page_aligned_and_may_exclude_the_entire_segment() {
    let mut bytes = image(EM_X86_64, 4096);
    bytes[0x1fff] = 42;
    let (out, stats) = pack(&bytes, Codec::Misa77(1), false, 0x2001, Bcj::Auto)
        .unwrap()
        .unwrap();
    assert_eq!(stats.prefix, 0x3000);
    assert_eq!(stats.raw, (LEN - 0x3000) as u64);
    assert_eq!(&out[0x1000..0x3000], &bytes[0x1000..0x3000]);
    for requested in [LEN, usize::MAX] {
        assert!(
            pack(&bytes, Codec::Zstd(3), false, requested, Bcj::Auto)
                .unwrap()
                .is_none()
        );
    }
}

#[test]
fn only_compress_pages_after_the_last_native_write() {
    for (machine, kind, page, boundary) in [
        (EM_X86_64, R_X86_64_RELATIVE, 4096, 0x7000),
        (EM_AARCH64, R_AARCH64_RELATIVE, 16384, 0x8000),
        (EM_AARCH64, R_AARCH64_RELATIVE, 65536, 0x10000),
    ] {
        let mut bytes = image(machine, page);
        put_u32(&mut bytes, EXTRA, PT_DYNAMIC);
        put_u64(&mut bytes, EXTRA + 8, 0x200);
        put_u64(&mut bytes, EXTRA + 16, 0x200);
        put_u64(&mut bytes, EXTRA + 32, 64);
        put_u64(&mut bytes, EXTRA + 40, 64);
        for (i, (tag, value)) in [(DT_RELA, 0x400), (DT_RELASZ, 24), (DT_RELAENT, 24)]
            .into_iter()
            .enumerate()
        {
            put_u64(&mut bytes, 0x200 + i * 16, tag.into());
            put_u64(&mut bytes, 0x208 + i * 16, value);
        }
        put_u64(&mut bytes, 0x400, 0x5ffc);
        put_u64(&mut bytes, 0x408, kind.into());
        put_u64(&mut bytes, 0x5ffc, 0x1234_5678_9abc_def0);
        let (out, stats) = pack(&bytes, Codec::Zstd(3), false, 0, Bcj::Auto)
            .unwrap()
            .unwrap();
        assert_eq!(u64_le(&out, 24), boundary as u64);
        assert_eq!(&out[0x200..boundary], &bytes[0x200..boundary]);
        assert_eq!(stats.raw, (LEN - boundary) as u64);
        assert_eq!(u64_le(&out, LOAD + 40), LEN as u64);
        assert_eq!(out.len() % page, 0);
        put_u64(&mut bytes, 0x400, (LEN - 8) as u64);
        assert!(
            pack(&bytes, Codec::Zstd(3), false, 0, Bcj::Auto)
                .unwrap()
                .is_none()
        );
    }
}

#[test]
fn combined_load_keeps_the_entire_dynamic_string_table_and_section_indices() {
    let mut bytes = image(EM_X86_64, 4096);
    put_u64(&mut bytes, 24, 0x5500);
    put_u32(&mut bytes, EXTRA, PT_DYNAMIC);
    for offset in [8, 16] {
        put_u64(&mut bytes, EXTRA + offset, 0x200);
    }
    for offset in [32, 40] {
        put_u64(&mut bytes, EXTRA + offset, 48);
    }
    put_u64(&mut bytes, 0x200, DT_STRTAB.into());
    put_u64(&mut bytes, 0x208, 0x1000);
    put_u64(&mut bytes, 0x210, DT_STRSZ.into());
    put_u64(&mut bytes, 0x218, 0x4001);
    // Without section bounds, the end of the table cannot be established.
    assert!(
        pack(&bytes, Codec::Zstd(3), false, 0, Bcj::Auto)
            .unwrap()
            .is_none()
    );

    bytes.resize(LEN + 4 * 64 + 1, 0);
    put_u64(&mut bytes, 40, LEN as u64);
    for (off, value) in [(58, 64u16), (60, 4), (62, 1)] {
        bytes[off..off + 2].copy_from_slice(&value.to_le_bytes());
    }
    let names = LEN + 64;
    put_u32(&mut bytes, names + 4, SHT_STRTAB);
    put_u64(&mut bytes, names + 24, (LEN + 256) as u64);
    put_u64(&mut bytes, names + 32, 1);
    let strings = LEN + 128;
    let text = LEN + 192;
    for (sh, ty, flags, start, size) in [
        (strings, SHT_STRTAB, SHF_ALLOC, 0x1000, 0x4001),
        (
            text,
            SHT_PROGBITS,
            SHF_ALLOC | SHF_EXECINSTR,
            0x5500,
            LEN - 0x5500,
        ),
    ] {
        put_u32(&mut bytes, sh + 4, ty);
        put_u64(&mut bytes, sh + 8, flags.into());
        put_u64(&mut bytes, sh + 16, start);
        put_u64(&mut bytes, sh + 24, start);
        put_u64(&mut bytes, sh + 32, size as u64);
    }
    let (out, stats) = pack(&bytes, Codec::Zstd(3), false, 0, Bcj::Auto)
        .unwrap()
        .unwrap();
    assert_eq!(u64_le(&out, 24), 0x6000);
    let shift = stats.saved as usize;
    assert_eq!(u64_le(&out, 40) as usize, LEN - shift);
    assert_eq!(u32_le(&out, strings - shift + 4), SHT_STRTAB);
    assert_eq!(u32_le(&out, text - shift + 4), SHT_NOBITS);
    assert_eq!(u64_le(&out, text - shift + 24), 0x5500);
    assert_eq!(u64_le(&out, text - shift + 32) as usize, LEN - 0x5500);
}

#[test]
fn a_partial_first_page_is_preserved_and_a_shared_last_page_is_rejected() {
    let mut bytes = image(EM_X86_64, 4096);
    put_u64(&mut bytes, LOAD + 8, 0x500);
    put_u64(&mut bytes, LOAD + 16, 0x1500);
    put_u64(&mut bytes, LOAD + 32, (LEN - 0x600) as u64);
    put_u64(&mut bytes, LOAD + 40, (LEN - 0x600) as u64);
    put_u32(&mut bytes, EXTRA, PT_LOAD);
    put_u32(&mut bytes, EXTRA + 4, PF_R | PF_W);
    put_u64(&mut bytes, EXTRA + 8, (LEN - 0x100) as u64);
    put_u64(&mut bytes, EXTRA + 16, (LEN + 0xf00) as u64);
    put_u64(&mut bytes, EXTRA + 32, 0x100);
    put_u64(&mut bytes, EXTRA + 40, 0x100);
    put_u64(&mut bytes, EXTRA + 48, 4096);
    bytes[0x500..0x1000].fill(0x4b);
    bytes[LEN - 0x100..].fill(0x7a);
    assert!(
        pack(&bytes, Codec::Misa77(1), false, 0, Bcj::Auto)
            .unwrap()
            .is_none()
    );

    put_u64(&mut bytes, EXTRA + 16, (LEN + 0x1f00) as u64);
    let (out, stats) = pack(&bytes, Codec::Misa77(1), false, 0, Bcj::Auto)
        .unwrap()
        .unwrap();
    assert_eq!(u64_le(&out, 24), 0x2000);
    assert_eq!(&out[0x500..0x1000], &bytes[0x500..0x1000]);
    assert_eq!((0x500 + u64_le(&out, LOAD + 32)) % 4096, 0);
    let next = u64_le(&out, EXTRA + 8);
    assert_eq!(next + stats.saved, (LEN - 0x100) as u64);
    assert_eq!(&out[next as usize..], &bytes[LEN - 0x100..]);
}
