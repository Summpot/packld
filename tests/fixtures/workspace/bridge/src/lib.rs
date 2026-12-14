#[unsafe(no_mangle)]
pub extern "C" fn check_catalog() -> u64 {
    assets::fingerprint()
}
