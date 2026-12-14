unsafe extern "C" {
    static messages: [u8; 131077];
    static mut cache: [u8; 131081];
}

fn main() {
    unsafe {
        assert_eq!(messages[..3], [23, 19, 44]);
        assert!(messages[3..].iter().all(|&b| b == 0));
        let data = &mut *(&raw mut cache);
        assert_eq!(data[..4], [9, 8, 7, 6]);
        assert!(data[4..].iter().all(|&b| b == 0));
        data[131080] = 47;
        assert_eq!(std::hint::black_box(data[131080]), 47);
    }
    println!("read-write");
}
