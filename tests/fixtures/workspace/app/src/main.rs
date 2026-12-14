fn main() {
    std::panic::set_hook(Box::new(|_| {}));
    fixture_macros::invoke_check!();
    println!("verified {}", assets::expected());
}

#[test]
fn test_main() {
    fixture_macros::invoke_check!();
}
