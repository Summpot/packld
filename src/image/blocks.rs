//! Independent image blocks. A BCJ transform never reads another worker's
//! bytes. The high bit of the stored size marks a filtered compressed block.
use super::CODE_BLOCK_SIZE;
use crate::{
    codec::{self, encoder},
    config::Bcj,
    pack::Target,
};

pub(super) struct Payload {
    pub bytes: Vec<u8>,
    pub bcj_blocks: usize,
    pub bcj_saved: usize,
}

// Prefer the longest history which still leaves two full blocks per
// worker. Small sections use 256 KiB blocks to balance other work.
fn block_size(len: usize, jobs: usize) -> usize {
    let per_job = len / jobs;
    if jobs == 1 || per_job >= 2 << 20 {
        1 << 20
    } else if per_job >= 1 << 20 {
        1 << 19
    } else {
        CODE_BLOCK_SIZE
    }
}

pub(super) fn compress(
    pool: &encoder::Pool,
    input: &[u8],
    target: Target,
    bcj: Bcj,
    jobs: usize,
) -> Payload {
    let try_bcj = bcj != Bcj::Off;
    let block_size = block_size(input.len(), jobs);
    let parts = pool.map_chunks(input, block_size, |block| {
        if !try_bcj {
            codec::encode_block(pool, block, None)
        } else if target.arm() {
            codec::encode_block(pool, block, Some(arm_bl))
        } else {
            codec::encode_split3(pool, block, x86_split3)
        }
    });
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
    Payload {
        bytes,
        bcj_blocks,
        bcj_saved,
    }
}

// Prefix-free x86-64 stream separation matching runtime/bcj.c:
// - targets (BCJ-normalized): E8/E9, 0F 80..8F, FF 15/25, REX + {8d,8b,89,3b,39} + RIP-relative ModRM
// - disps (raw 4-byte): REX + {8d,8b,89,3b,39} + [reg+disp32] ModRM
// Prefix bytes stay in `main`, guaranteeing a lossless bijection on any byte stream.
fn match_x86(s: &[u8]) -> Option<(usize, bool)> {
    match s {
        [0xe8 | 0xe9, _, _, _, _, ..] => Some((1, true)),
        [0x0f, 0x80..=0x8f, _, _, _, _, ..] => Some((2, true)),
        [0xff, 0x15 | 0x25, _, _, _, _, ..] => Some((2, true)),
        [
            0x40..=0x4f,
            0x8d | 0x8b | 0x89 | 0x3b | 0x39,
            m,
            _,
            _,
            _,
            _,
            ..,
        ] if m & 0xc7 == 5 => Some((3, true)),
        [
            0x40..=0x4f,
            0x8d | 0x8b | 0x89 | 0x3b | 0x39,
            m,
            _,
            _,
            _,
            _,
            ..,
        ] if (m & 0xc0) == 0x80 && (m & 7) != 4 => Some((3, false)),
        _ => None,
    }
}

fn x86_split3(bytes: &[u8]) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    let mut main = Vec::with_capacity(bytes.len());
    let mut targets = Vec::new();
    let mut disps = Vec::new();
    let mut pos = 0;
    while pos < bytes.len() {
        if let Some((p, is_target)) = match_x86(&bytes[pos..]) {
            main.extend_from_slice(&bytes[pos..pos + p]);
            pos += p + 4;
            let mut v = u32::from_le_bytes(bytes[pos - 4..pos].try_into().unwrap());
            if is_target {
                if v.wrapping_add(1 << 24) < 1 << 25 {
                    let target = v.wrapping_add(pos as u32);
                    v = (((target << 7) as i32) >> 7) as u32;
                }
                targets.extend_from_slice(&v.to_le_bytes());
            } else {
                disps.extend_from_slice(&v.to_le_bytes());
            }
        } else {
            main.push(bytes[pos]);
            pos += 1;
        }
    }
    (main, targets, disps)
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
    fn longer_histories_keep_parallel_blocks_available() {
        let mib = 1 << 20;
        assert_eq!(block_size(mib, 1), mib);
        for jobs in 2..=8 {
            assert_eq!(block_size(jobs * mib - 1, jobs), mib / 4);
            assert_eq!(block_size(jobs * mib, jobs), mib / 2);
            assert_eq!(block_size(2 * jobs * mib - 1, jobs), mib / 2);
            assert_eq!(block_size(2 * jobs * mib, jobs), mib);
        }
    }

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
            let pool = encoder::pool(jobs, false);
            compress(&pool, &input, Target::WindowsX64, Bcj::Auto, 8).bytes
        };
        assert_eq!(run(1), run(8));
    }

    #[test]
    fn random_blocks_round_trip_through_runtime_inverses() {
        use std::{fs, process::Command};
        let tmp = crate::temp::tempdir().unwrap();
        let input = tmp.path().join("input");
        let output = tmp.path().join("output");
        let mut seed = 0x87cdb62bu32;
        let mut random = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed as u8
        };
        for arm in [false, true] {
            let exe = tmp
                .path()
                .join(if arm { "bcj_arm.exe" } else { "bcj_x86.exe" });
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
            cc.arg(if arm {
                "-DPACKLD_TEST_ARM_BCJ"
            } else {
                "-DPACKLD_TEST_X86_BCJ"
            });
            assert!(
                cc.args([
                    "-O2",
                    "-Iruntime",
                    "-D_CRT_SECURE_NO_WARNINGS",
                    "runtime/bcj.c",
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
                    let op: &[u8] = match i % 7 {
                        0 => &[0xe8],
                        1 => &[0xe9],
                        2 => &[0x0f, 0x80 | (random() & 15)],
                        3 => &[0xff, 0x15],
                        4 => &[0xff, 0x25],
                        5 => &[
                            0x40 | (random() & 15),
                            [0x8d, 0x8b, 0x89, 0x3b, 0x39][i % 5],
                            5 | (random() & 0x38),
                        ],
                        _ => &[
                            0x40 | (random() & 15),
                            [0x8d, 0x8b, 0x89, 0x3b, 0x39][i % 5],
                            0x80 | (random() & 0x38) | ([0, 1, 2, 3, 5, 6, 7][i % 7]),
                        ],
                    };
                    chunk[start..start + op.len()].copy_from_slice(op);
                    chunk[start + op.len() + 3] = if random() & 1 == 0 { 0 } else { 255 };
                }
                original.extend_from_slice(&bytes);
                if arm {
                    arm_bl(&mut bytes);
                    encoded.extend_from_slice(&(len as u32).to_le_bytes());
                    encoded.extend_from_slice(&bytes);
                } else {
                    let (m, t, d) = x86_split3(&bytes);
                    assert_eq!(m.len() + t.len() + d.len(), len);
                    encoded.extend_from_slice(&(len as u32).to_le_bytes());
                    encoded.extend_from_slice(&(m.len() as u32).to_le_bytes());
                    encoded.extend_from_slice(&(t.len() as u32).to_le_bytes());
                    encoded.extend_from_slice(&(d.len() as u32).to_le_bytes());
                    encoded.extend_from_slice(&m);
                    encoded.extend_from_slice(&t);
                    encoded.extend_from_slice(&d);
                }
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
                "arm={arm}"
            );
        }
    }

    #[test]
    fn rip_relative_and_adrp_wrap_at_operand_boundaries() {
        let x86 = [
            0x4f, 0x89, 0x3d, 0xff, 0xff, 0xff, 0, 0xff, 0x25, 0xf3, 0xff, 0xff, 0xff,
        ];
        let (m, t, d) = x86_split3(&x86);
        assert_eq!(m, [0x4f, 0x89, 0x3d, 0xff, 0x25]);
        assert_eq!(&t[0..4], &0xff00_0006u32.to_le_bytes());
        assert_eq!(&t[4..8], &[0; 4]);
        assert!(d.is_empty());

        // Near calls, jumps and conditional jumps to the same label
        // should become identical words in the target stream.
        let branches = [0xe8, 11, 0, 0, 0, 0xe9, 6, 0, 0, 0, 0x0f, 0x8c, 0, 0, 0, 0];
        let (m, t, d) = x86_split3(&branches);
        assert_eq!(m, [0xe8, 0xe9, 0x0f, 0x8c]);
        assert_eq!(t, 16u32.to_le_bytes().repeat(3));
        assert!(d.is_empty());

        let mut arm = vec![0; 4096];
        arm.extend_from_slice(&0xf0ff_ffffu32.to_le_bytes());
        assert!(arm_bl(&mut arm));
        assert_eq!(&arm[4096..], &0x9000_001fu32.to_le_bytes());
    }

    #[test]
    fn x86_skips_nested_opcodes_and_leaves_partial_operands_untouched() {
        let bytes = [
            0xe8, 0xff, 0xff, 0xff, 0, // wraps to negative
            0xe8, 0xe8, 0, 0, 0x7f, // invalid high byte -> kept verbatim in targets
            0xe8, 0xe8, 0, 0, 0xff, // nested candidate -> wraps
            0xe8, 0, 0, 0, // truncated -> kept in main
        ];
        let (m, t, d) = x86_split3(&bytes);
        assert_eq!(m, [0xe8, 0xe8, 0xe8, 0xe8, 0, 0, 0]);
        assert_eq!(&t[0..4], &0xff00_0004u32.to_le_bytes());
        assert_eq!(&t[4..8], &[0xe8, 0, 0, 0x7f]);
        assert_eq!(&t[8..12], &0xff00_00f7u32.to_le_bytes());
        assert!(d.is_empty());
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
    fn equal_or_larger_blocks_stay_plain_and_savings_include_alignment() {
        let mut raw = vec![0u8; CODE_BLOCK_SIZE];
        for i in 0..40_000i32 {
            raw.push(0xe8);
            raw.extend_from_slice(&(-5 * (i + 1)).to_le_bytes());
        }
        raw.extend_from_slice(&[0xe8; 3]);
        let pack = |bcj, jobs| {
            compress(
                &encoder::pool(1, false),
                &raw,
                Target::WindowsX64,
                bcj,
                jobs,
            )
        };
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
        // Repeated E8 00 00 00 00 compresses better unfiltered than after normalization.
        let calls = [0xe8, 0, 0, 0, 0].repeat(8192);
        let b = codec::encode_split3(&encoder::pool(1, false), &calls, x86_split3);
        assert_eq!(b.saved, 0);
        let mut bytes = Vec::new();
        b.append_to(&mut bytes);
        assert_eq!(
            bytes,
            compress(
                &encoder::pool(1, false),
                &calls,
                Target::LinuxX64,
                Bcj::Off,
                1
            )
            .bytes
        );
    }
}
