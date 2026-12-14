use super::{program, run, source};
use misa77::CompressionMode::*;
use std::{fs, path::Path};
use tempfile::TempDir;

fn case(batch: &mut Vec<u8>, raw: &[u8], packed: &[u8], valid: bool) {
    for field in [raw.len() as u32, packed.len() as u32, u32::from(valid)] {
        batch.extend_from_slice(&field.to_le_bytes());
    }
    batch.extend_from_slice(packed);
    batch.extend_from_slice(raw);
}

#[test]
fn light_decoder_handles_fixed_width_copies_at_block_edges() {
    let tmp = TempDir::new().unwrap();
    let exe = tmp.path().join("decode.exe");
    let path = tmp.path().join("cases.bin");
    run(program("clang", tmp.path())
        .args(["-std=c11", "-O2", "-D_CRT_SECURE_NO_WARNINGS"])
        .arg(source("decode.c"))
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("runtime/misa77.c"))
        .arg("-o")
        .arg(&exe));

    let mut batch = Vec::new();
    for mode in [
        LightFast,
        LightSwift,
        LightBalanced,
        LightKeen,
        LightOptimal,
    ] {
        for &len in &[33, 64, 127, 257, 4095, 65571, 262144] {
            let raw: Vec<u8> = (0..len).map(|i| ((i % 199) ^ (i >> 12)) as u8).collect();
            let packed = misa77::compress(&raw, mode).unwrap();
            case(&mut batch, &raw, &packed, true);
        }
    }

    // One 33-byte literal, a match at the minimum distance, a second run,
    // then a match immediately before the minimum 32-byte suffix.
    for count in [
        0usize, 1, 6, 7, 8, 31, 32, 33, 63, 64, 65, 261, 262, 263, 517, 65535,
    ] {
        for size in [4usize, 32] {
            let mut raw: Vec<u8> = (0..33).collect();
            raw.extend_from_within(..32);
            raw.extend((0..count).map(|i| (i ^ 73) as u8));
            let start = raw.len() - 33;
            raw.extend_from_within(start..start + size);
            raw.extend(32..64);
            let mut encoded = (raw.len() as u64).to_le_bytes().to_vec();
            encoded.extend_from_slice(&32u64.to_le_bytes());
            encoded.extend([0xfd, 0, 0, 26]);
            encoded.extend([((count.min(7) << 5) | (size - 3)) as u8, 0, 0]);
            if count >= 7 {
                encoded.extend(std::iter::repeat_n(255, (count - 7) / 255));
                encoded.push(((count - 7) % 255) as u8);
            }
            encoded.extend_from_slice(&raw[65..65 + count]);
            encoded.extend_from_slice(&raw[..33]);
            encoded.extend(32..64);
            case(&mut batch, &raw, &encoded, true);
            for (index, byte) in [
                (16, 0xe0),
                (16, 0xff),
                (17, 1),
                (8, 31),
                (0, encoded[0] ^ 1),
            ] {
                let mut invalid = encoded.clone();
                invalid[index] = byte;
                case(&mut batch, &raw, &invalid, false);
            }
            case(&mut batch, &raw, &encoded[..encoded.len() - 1], false);
        }
    }
    let mut truncated = 64u64.to_le_bytes().to_vec();
    truncated.extend_from_slice(&32u64.to_le_bytes());
    truncated.extend([0xfd, 0, 0, 255, 255]);
    truncated.extend([0; 32]);
    for len in 1..=truncated.len() {
        case(&mut batch, &[0; 64], &truncated[..len], false);
    }
    fs::write(&path, batch).unwrap();
    run(program(exe, tmp.path()).arg(path));
}
