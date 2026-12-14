//! Independent image blocks. A BCJ transform never reads another worker's
//! bytes. The high bit of the stored size marks a filtered compressed block.
use super::CODE_BLOCK_SIZE;
use crate::{
    codec::Filter,
    config::{Bcj, Codec},
    pack::Target,
};
use anyhow::Result;
use rayon::prelude::*;

pub(super) struct Payload {
    pub bytes: Vec<u8>,
    pub bcj_blocks: usize,
    pub bcj_saved: usize,
}

pub(super) fn compress(
    codec: Codec,
    input: &[u8],
    target: Target,
    bcj: Bcj,
    jobs: usize,
) -> Result<Payload> {
    let try_bcj = bcj == Bcj::On || (bcj == Bcj::Auto && jobs > 1);
    let transform: Filter = if target.arm() { arm_bl } else { x86_call };
    let parts = input
        .par_chunks(CODE_BLOCK_SIZE)
        .map(|block| codec.encode_block(block, try_bcj.then_some(transform)))
        .collect::<Result<Vec<_>>>()?;
    let total = parts.iter().map(|b| b.span()).sum();
    let mut bytes = Vec::with_capacity(total);
    let mut bcj_blocks = 0;
    let mut bcj_saved = 0;
    for block in parts {
        if block.saved != 0 {
            bcj_blocks += 1;
            bcj_saved += block.saved;
        }
        block.append_to(&mut bytes);
    }
    Ok(Payload {
        bytes,
        bcj_blocks,
        bcj_saved,
    })
}

// The inverse in runtime/bcj.c makes exactly the same decisions on arbitrary
// byte strings. Always consume five bytes for E8, even for unconverted words.
// Sign-extending 25 bits preserves the set of high bytes {00, ff}.
fn x86_call(bytes: &mut [u8]) -> bool {
    let mut changed = false;
    let mut pos = 0;
    while pos + 5 <= bytes.len() {
        if bytes[pos] != 0xe8 {
            pos += 1;
            continue;
        }
        pos += 5;
        let field = &mut bytes[pos - 4..pos];
        let v = u32::from_le_bytes(field[..].try_into().unwrap());
        if v.wrapping_add(1 << 24) < 1 << 25 {
            let target = v.wrapping_add(pos as u32);
            let signed = ((target << 7) as i32) >> 7;
            field.copy_from_slice(&signed.to_le_bytes());
            changed = true;
        }
    }
    changed
}

// AArch64 BL has a signed 26-bit displacement in instruction units. The
// upper six bits stay unchanged, so no side table or opcode recovery is needed.
fn arm_bl(bytes: &mut [u8]) -> bool {
    let mut changed = false;
    for (index, word) in bytes.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let v = u32::from_le_bytes(*word);
        if v >> 26 == 0b100101 && index != 0 {
            *word = (0x9400_0000 | (v.wrapping_add(index as u32) & 0x03ff_ffff)).to_le_bytes();
            changed = true;
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn x86_skips_nested_opcodes_and_leaves_partial_operands_untouched() {
        let mut bytes = [
            0xe8, 0xff, 0xff, 0xff, 0, // wraps to negative
            0xe8, 0xe8, 0, 0, 0x7f, // invalid high byte
            0xe8, 0xe8, 0, 0, 0xff, // nested candidate
            0xe8, 0, 0, 0, // truncated
        ];
        let original = bytes;
        assert!(x86_call(&mut bytes));
        assert_eq!(&bytes[1..5], &0xff00_0004u32.to_le_bytes());
        assert_eq!(&bytes[5..10], &original[5..10]);
        assert_eq!(&bytes[11..15], &0xff00_00f7u32.to_le_bytes());
        assert_eq!(&bytes[15..], &original[15..]);
    }

    #[test]
    fn arm_bl_wraps_only_the_operand_in_instruction_units() {
        let mut bytes = [0x9400_0000u32, 0x97ff_ffff, 0x17ff_ffff, 0x9400_0000]
            .map(u32::to_le_bytes)
            .concat();
        bytes.extend_from_slice(&[1, 2, 3]);
        assert!(arm_bl(&mut bytes));
        let (words, tail) = bytes.as_chunks::<4>();
        let decoded: Vec<_> = words.iter().copied().map(u32::from_le_bytes).collect();
        assert_eq!(
            decoded,
            [0x9400_0000, 0x9400_0000, 0x17ff_ffff, 0x9400_0003]
        );
        assert_eq!(tail, [1, 2, 3]);
    }

    #[test]
    fn equal_or_larger_blocks_stay_plain_and_savings_include_alignment() {
        let mut raw = vec![0u8; CODE_BLOCK_SIZE];
        for i in 0..40_000i32 {
            raw.push(0xe8);
            raw.extend_from_slice(&(-5 * (i + 1)).to_le_bytes());
        }
        raw.extend_from_slice(&[0xe8; 3]);
        for codec in [Codec::Zstd(3), Codec::Misa77(1)] {
            let pack = |bcj, jobs| compress(codec, &raw, Target::WindowsX64, bcj, jobs).unwrap();
            let plain = pack(Bcj::Off, 8);
            assert_eq!(plain.bytes, pack(Bcj::Auto, 1).bytes);
            let filtered = pack(Bcj::Auto, 8);
            assert_eq!(filtered.bcj_blocks, 1);
            assert_eq!(plain.bytes.len() - filtered.bytes.len(), filtered.bcj_saved);
            assert_eq!(filtered.bytes, pack(Bcj::On, 1).bytes);
            // Repeated E8 00 00 00 00 occupies more space after conversion.
            let calls = [0xe8, 0, 0, 0, 0].repeat(8192);
            let b = codec.encode_block(&calls, Some(x86_call)).unwrap();
            assert_eq!(b.saved, 0);
            let mut bytes = Vec::new();
            b.append_to(&mut bytes);
            assert_eq!(
                bytes,
                compress(codec, &calls, Target::LinuxX64, Bcj::Off, 1)
                    .unwrap()
                    .bytes
            );
        }
    }
}
