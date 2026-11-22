/// On arm64, the macOS 11 loader understands the chained fixup format, even
/// when the linker defaults to eager rebasing at that deployment target.
/// Intel builds still support macOS 10.12 and keep its original format.
fn use_arm64_chained_fixups(binary: &str) {
    if std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("aarch64") {
        println!("cargo:rustc-link-arg-bin={binary}=-Wl,-fixup_chains");
    }
}
