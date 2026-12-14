use std::{cell::Cell, hint::black_box, sync::atomic::{AtomicUsize, Ordering}};

#[unsafe(link_section = ".packld")]
static CATALOG: [u8; 3 * 1024 * 1024 + 19] = *include_bytes!(concat!(env!("OUT_DIR"), "/bytes.bin"));

thread_local! {
    static COUNT: Cell<usize> = const { Cell::new(11) };
}

#[inline(never)]
pub fn read() -> &'static [u8] {
    black_box(&CATALOG)
}

pub fn fingerprint() -> u64 {
    read().iter().fold(0u64, |s, &b| s.wrapping_mul(31).wrapping_add(u64::from(b)))
}

pub fn expected() -> u64 {
    env!("FINGERPRINT").parse().unwrap()
}

#[cfg(target_os = "linux")]
fn check_protection() {
    let address = read().as_ptr() as usize;
    let maps = std::fs::read_to_string("/proc/self/maps").unwrap();
    let mut found = false;
    for line in maps.lines() {
        let mut fields = line.split_whitespace();
        let (lo, hi) = fields.next().unwrap().split_once('-').unwrap();
        let range = usize::from_str_radix(lo, 16).unwrap()..usize::from_str_radix(hi, 16).unwrap();
        let protection = fields.next().unwrap();
        if range.contains(&address) {
            assert!(protection.starts_with("r--"), "{line}");
            found = true;
        }
    }
    assert!(found);
}

#[cfg(windows)]
fn check_protection() {
    #[repr(C)]
    #[derive(Default)]
    struct Region {
        base: usize,
        allocation_base: usize,
        allocation_protect: u32,
        partition_id: u16,
        size: usize,
        state: u32,
        protect: u32,
        kind: u32,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn VirtualQuery(ptr: *const u8, result: *mut Region, size: usize) -> usize;
    }
    let mut region = Region::default();
    let size = size_of::<Region>();
    unsafe {
        assert_eq!(VirtualQuery(read().as_ptr(), &mut region, size), size);
    }
    assert_eq!(region.protect & 255, 2);
}

pub fn check() {
    assert_eq!(fingerprint(), expected());
    check_protection();
    let drops = AtomicUsize::new(0);
    struct DropCount<'a>(&'a AtomicUsize);
    impl Drop for DropCount<'_> {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }
    std::thread::scope(|scope| {
        for i in 0..6 {
            let drops = &drops;
            scope.spawn(move || {
                assert_eq!(COUNT.replace(i), 11);
                assert_eq!(COUNT.get(), i);
                assert_eq!(read()[i], i as u8);
                let fail = std::panic::catch_unwind(|| {
                    let _guard = DropCount(drops);
                    panic!("unwind test");
                });
                assert!(fail.is_err());
            });
        }
    });
    assert_eq!(drops.load(Ordering::SeqCst), 6);
    assert_eq!(COUNT.get(), 11);
}

#[test]
fn runtime() {
    check();
}
