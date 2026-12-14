use std::{env, fs, path::PathBuf};

fn main() {
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let mut data = Vec::new();
    let mut state = 32491u32;
    let sentence = b"partial blocks, repeats and literal runs\n";
    for i in 0..(3 * 1024 * 1024 + 19) {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        data.push(match i / (1024 * 1024) {
            0 => (i % 239) as u8,
            1 => state as u8,
            _ => sentence[i % sentence.len()],
        });
    }
    let fingerprint = data.iter().fold(0u64, |s, &b| s.wrapping_mul(31).wrapping_add(u64::from(b)));
    fs::write(out.join("bytes.bin"), data).unwrap();
    println!("cargo:rustc-env=FINGERPRINT={fingerprint}");
}
