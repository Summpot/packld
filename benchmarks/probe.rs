use std::{hint::black_box, io::Write};

#[cfg(assets)]
#[unsafe(link_section = ".packld")]
static CATALOG: [u8; include_bytes!(env!("CATALOG")).len()] = *include_bytes!(env!("CATALOG"));

fn main() {
    #[cfg(assets)]
    let data: &[u8] = black_box(&CATALOG);
    #[cfg(not(assets))]
    let data: &[u8] = black_box(b"code only");
    println!("ready {:02x} {:02x}", data[0], data[data.len() - 1]);
    std::io::stdout().flush().unwrap();
    let hash = data.iter().fold(0u64, |v, &x| v.wrapping_mul(31).wrapping_add(u64::from(x)));
    println!("{} {hash:016x}", data.len());
}
