//! Independent image blocks. A BCJ transform never reads another worker's
//! bytes. The high bit of the stored size marks a filtered compressed block.
use super::CODE_BLOCK_SIZE;
use crate::{
    codec::{self, Filter},
    config::Bcj,
    pack::Target,
};
use rayon::prelude::*;

pub(super) struct Payload {
    pub bytes: Vec<u8>,
    pub plz_direct: bool,
    pub bcj_blocks: usize,
    pub bcj_saved: usize,
}

pub(super) fn compress(input: &[u8], target: Target, bcj: Bcj, jobs: usize) -> Payload {
    let try_bcj = bcj != Bcj::Off;
    let transform: Filter = if target.arm() { arm_bl } else { x86_call };
    // A single decoder can use a longer history without reducing the
    // number of work items available to parallel startup.
    let block_size = if jobs == 1 { 1 << 20 } else { CODE_BLOCK_SIZE };
    let parts = input
        .par_chunks(block_size)
        .map(|block| codec::encode_block(block, try_bcj.then_some(transform)))
        .collect::<Vec<_>>();
    let total = parts.iter().map(|b| b.span()).sum();
    let plz_direct = parts.iter().all(|b| b.plz_direct());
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
    Payload {
        bytes,
        plz_direct,
        bcj_blocks,
        bcj_saved,
    }
}

// Consume the complete operand even outside the signed 25-bit window.
// Neither scan can then mistake a rewritten byte for a nested opcode.
fn x86_call(bytes: &mut [u8]) -> bool {
    let mut changed = false;
    let mut pos = 0;
    while pos + 5 <= bytes.len() {
        pos += match &bytes[pos..] {
            [0xe8, ..] => 5,
            [0xff, 0x15 | 0x25, _, _, _, _, ..] => 6,
            [
                0x40..=0x4f,
                0x8d | 0x8b | 0x89 | 0x3b | 0x39,
                m,
                _,
                _,
                _,
                _,
                ..,
            ] if m & 0xc7 == 5 => 7,
            _ => {
                pos += 1;
                continue;
            }
        };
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

// B/BL use instruction units. ADRP splits its page displacement between
// immlo (30:29) and immhi (23:5). Block starts are 4 KiB aligned.
fn arm_bl(bytes: &mut [u8]) -> bool {
    let mut changed = false;
    for (index, word) in bytes.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let v = u32::from_le_bytes(*word);
        let encoded = if matches!(v >> 26, 0x25 | 0x05) {
            (v & 0xfc00_0000) | (v.wrapping_add(index as u32) & 0x03ff_ffff)
        } else if v & 0x9f00_0000 == 0x9000_0000 {
            let imm = ((v >> 29) & 3) | ((v >> 3) & 0x1f_fffc);
            let page = imm.wrapping_add((index >> 10) as u32);
            (v & 0x9f00_001f) | ((page & 3) << 29) | ((page & 0x1f_fffc) << 3)
        } else {
            continue;
        };
        if encoded != v {
            *word = encoded.to_le_bytes();
            changed = true;
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compression_is_independent_of_worker_count() {
        // Exercise distinct block sizes and dense branch targets.
        let mut input = vec![0x90; CODE_BLOCK_SIZE + 8197];
        for (i, bytes) in input.as_chunks_mut::<64>().0.iter_mut().enumerate() {
            bytes[0] = 0xe8;
            bytes[1..5].copy_from_slice(&(-(i as i32 * 64 + 5)).to_le_bytes());
            bytes[5..7].copy_from_slice(&(i as u16 % 113).to_le_bytes());
        }
        let run = |jobs| {
            crate::codec::encoder::pool(jobs, false)
                .unwrap()
                .install(|| compress(&input, Target::WindowsX64, Bcj::Auto, 8).bytes)
        };
        assert_eq!(run(1), run(8));
    }

    #[test]
    fn random_blocks_round_trip_through_runtime_inverses() {
        use std::{fs, process::Command};
        let tmp = tempfile::tempdir().unwrap();
        let exe = tmp.path().join("bcj.exe");
        let input = tmp.path().join("input");
        let output = tmp.path().join("output");
        let mut seed = 0x87cdb62bu32;
        let mut random = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed as u8
        };
        for (arm, asm) in [(false, false), (true, false), (false, true)] {
            if asm && !cfg!(target_arch = "x86_64") {
                continue;
            }
            let mut cc = Command::new(std::env::var_os("PACKLD_CLANG").unwrap_or("clang".into()));
            if cfg!(target_env = "msvc") {
                let arch = std::env::consts::ARCH;
                cc.arg(format!("--target={arch}-pc-windows-msvc"));
                if let Some(tool) = find_msvc_tools::find_tool(arch, "cl.exe") {
                    for (key, value) in tool.env() {
                        cc.env(key, value);
                    }
                }
            }
            cc.arg(if asm {
                "-DPACKLD_TEST_ASM_BCJ"
            } else if arm {
                "-DPACKLD_TEST_ARM_BCJ"
            } else {
                "-DPACKLD_TEST_X86_BCJ"
            });
            assert!(
                cc.args([
                    "-O2",
                    "-D_CRT_SECURE_NO_WARNINGS",
                    if asm {
                        "runtime/bcj_x86_64.S"
                    } else {
                        "runtime/bcj.c"
                    },
                    "tests/fixtures/c/bcj.c",
                    "-o"
                ])
                .arg(&exe)
                .status()
                .unwrap()
                .success()
            );
            let mut encoded = Vec::new();
            let mut original = Vec::new();
            for len in (0..160).chain([4095, 4096, 4099, 4100, 65537, 1 << 20]) {
                let mut bytes = (0..len).map(|_| random()).collect::<Vec<_>>();
                for (i, chunk) in bytes.as_chunks_mut::<31>().0.iter_mut().enumerate() {
                    if arm {
                        continue;
                    }
                    let start = (random() % 16) as usize;
                    let op: &[u8] = match i % 4 {
                        0 => &[0xe8],
                        1 => &[0xff, 0x15],
                        2 => &[0xff, 0x25],
                        _ => &[
                            0x40 | (random() & 15),
                            [0x8d, 0x8b, 0x89, 0x3b, 0x39][i % 5],
                            5 | (random() & 0x38),
                        ],
                    };
                    chunk[start..start + op.len()].copy_from_slice(op);
                    chunk[start + op.len() + 3] = if random() & 1 == 0 { 0 } else { 255 };
                }
                original.extend_from_slice(&bytes);
                if arm {
                    arm_bl(&mut bytes);
                } else {
                    x86_call(&mut bytes);
                }
                encoded.extend_from_slice(&(len as u32).to_le_bytes());
                encoded.extend_from_slice(&bytes);
            }
            fs::write(&input, encoded).unwrap();
            assert!(
                Command::new(&exe)
                    .arg(&input)
                    .arg(&output)
                    .status()
                    .unwrap()
                    .success()
            );
            let restored = fs::read(&output).unwrap();
            assert_eq!(restored.len(), original.len());
            assert_eq!(
                restored.iter().zip(original).position(|(&a, b)| a != b),
                None,
                "arm={arm} asm={asm}"
            );
        }
    }

    #[test]
    fn rip_relative_and_adrp_wrap_at_operand_boundaries() {
        let mut x86 = [
            0x4f, 0x89, 0x3d, 0xff, 0xff, 0xff, 0, 0xff, 0x25, 0xf3, 0xff, 0xff, 0xff,
        ];
        assert!(x86_call(&mut x86));
        assert_eq!(&x86[3..7], &0xff00_0006u32.to_le_bytes());
        assert_eq!(&x86[9..], &[0; 4]);
        let mut arm = vec![0; 4096];
        arm.extend_from_slice(&0xf0ff_ffffu32.to_le_bytes());
        assert!(arm_bl(&mut arm));
        assert_eq!(&arm[4096..], &0x9000_001fu32.to_le_bytes());
    }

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
            [0x9400_0000, 0x9400_0000, 0x1400_0001, 0x9400_0003]
        );
        assert_eq!(tail, [1, 2, 3]);
    }

    #[test]
    fn plz_direct_requires_every_block_to_fit_the_subset() {
        let encode = |bytes: &[u8]| compress(bytes, Target::WindowsX64, Bcj::Off, 2);
        let mut seed = 17u32;
        let mut input = (0..CODE_BLOCK_SIZE)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                seed as u8
            })
            .collect::<Vec<_>>();
        input.resize(CODE_BLOCK_SIZE * 2, 0);
        let direct = encode(&input);
        assert!(direct.plz_direct);
        assert_eq!(direct.bytes.len(), 8 + CODE_BLOCK_SIZE + 16);
        for n in 0..4096 {
            input.extend_from_slice(
                format!("key={n:05} parent={} value={n:05}\n", n % 73).as_bytes(),
            );
        }
        let full = encode(&input);
        assert!(!full.plz_direct);
        assert!(full.bytes.starts_with(&direct.bytes));
    }

    #[test]
    fn equal_or_larger_blocks_stay_plain_and_savings_include_alignment() {
        let mut raw = vec![0u8; CODE_BLOCK_SIZE];
        for i in 0..40_000i32 {
            raw.push(0xe8);
            raw.extend_from_slice(&(-5 * (i + 1)).to_le_bytes());
        }
        raw.extend_from_slice(&[0xe8; 3]);
        let pack = |bcj, jobs| compress(&raw, Target::WindowsX64, bcj, jobs);
        let plain = pack(Bcj::Off, 8);
        let single = pack(Bcj::Auto, 1);
        assert_eq!(single.bcj_blocks, 1);
        assert_eq!(single.bytes, pack(Bcj::On, 1).bytes);
        assert_eq!(
            pack(Bcj::Off, 1).bytes.len() - single.bytes.len(),
            single.bcj_saved
        );
        assert_eq!(
            u32::from_le_bytes(single.bytes[4..8].try_into().unwrap()) as usize,
            raw.len()
        );
        assert_eq!(
            u32::from_le_bytes(plain.bytes[4..8].try_into().unwrap()) as usize,
            CODE_BLOCK_SIZE
        );
        let filtered = pack(Bcj::Auto, 8);
        assert_eq!(filtered.bcj_blocks, 1);
        assert_eq!(plain.bytes.len() - filtered.bytes.len(), filtered.bcj_saved);
        assert_eq!(filtered.bytes, pack(Bcj::On, 8).bytes);
        // Repeated E8 00 00 00 00 occupies more space after conversion.
        let calls = [0xe8, 0, 0, 0, 0].repeat(8192);
        let b = codec::encode_block(&calls, Some(x86_call));
        assert_eq!(b.saved, 0);
        let mut bytes = Vec::new();
        b.append_to(&mut bytes);
        assert_eq!(bytes, compress(&calls, Target::LinuxX64, Bcj::Off, 1).bytes);
    }
}
