use std::hint::black_box;

static TABLE: [u8; 524_289] = [0x7b; 524_289];

fn main() {
    let bytes = black_box(&TABLE);
    assert!(bytes.iter().all(|&b| b == 0x7b));
    println!("{} {}", bytes.len(), bytes[bytes.len() - 1]);
}
