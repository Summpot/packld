unsafe extern "C" {
    fn c_affine(x: i32) -> i32;
    fn get_catalog() -> *const u8;
}

fn main() {
    let x = std::hint::black_box(6);
    unsafe {
        assert_eq!(c_affine(x), 33);
        assert_eq!(*get_catalog().add(3), 0xa4);
    }
    println!("ffi-lto");
}
