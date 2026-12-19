use super::{program, run, source};
use std::{fs, path::Path};
use tempfile::TempDir;

pub(super) fn case(batch: &mut Vec<u8>, raw: &[u8], packed: &[u8], valid: bool) {
    for field in [raw.len() as u32, packed.len() as u32, u32::from(valid)] {
        batch.extend_from_slice(&field.to_le_bytes());
    }
    batch.extend_from_slice(packed);
    batch.extend_from_slice(raw);
}

pub(super) fn check(batch: Vec<u8>) {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("cases.bin");
    fs::write(&path, batch).unwrap();
    let runtime = Path::new(env!("CARGO_MANIFEST_DIR")).join("runtime");
    for (idx, pe_probe) in (if cfg!(windows) {
        &[false, true][..]
    } else {
        &[false][..]
    })
    .iter()
    .enumerate()
    {
        let exe = tmp.path().join(format!("decode_{idx}.exe"));
        let mut cc = program("clang", tmp.path());
        if *pe_probe {
            cc.arg("-DPACKLD_PLZ_PE");
        }
        cc.arg(runtime.join("plz.c"));
        run(cc
            .args(["-std=c11", "-Oz", "-D_CRT_SECURE_NO_WARNINGS"])
            .arg(source("decode.c"))
            .arg("-o")
            .arg(&exe));
        run(program(&exe, tmp.path()).arg(&path));
    }
}
