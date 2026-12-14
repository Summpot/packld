use proc_macro::TokenStream;

#[unsafe(link_section = ".packld")]
static SPELLING: [u8; 180_037] = [b'!'; 180_037];

#[proc_macro]
pub fn invoke_check(_: TokenStream) -> TokenStream {
    assert!(std::hint::black_box(&SPELLING).iter().all(|&c| c == b'!'));
    "assets::check()".parse().unwrap()
}
