fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
    {
        // winrt-notification brings windows 0.24's bundled import library.
        // On Rust 1.100 its vertdll entries can capture std's futex imports.
        // Resolve these through the Windows SDK before that legacy library.
        // https://github.com/rust-lang/rust/issues/165915
        println!("cargo:rustc-link-lib=synchronization");
    }
}
