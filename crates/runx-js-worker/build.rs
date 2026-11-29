//! The worker's source-tree digest, made at build time from the sources it
//! builds from, which it reports when it starts (reuse contract,
//! `implementation`).

#![expect(
    clippy::disallowed_methods,
    reason = "a build script reads what cargo sets for it"
)]
// Cargo reads a build script's instructions from its standard output.
#![allow(clippy::print_stdout)]

include!("../runx-runtime/source_digest.rs");
include!("../macos_link.rs");

fn main() -> std::io::Result<()> {
    let manifest = PathBuf::from(
        std::env::var_os("CARGO_MANIFEST_DIR")
            .ok_or_else(|| std::io::Error::other("CARGO_MANIFEST_DIR is unset"))?,
    );
    let (digest, read) = source_digest(&manifest)?;
    println!("cargo:rustc-env=RUNX_JS_WORKER_SOURCE_DIGEST={digest}");
    println!("cargo:rerun-if-changed=../runx-runtime/source_digest.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo:rerun-if-env-changed=MACOSX_DEPLOYMENT_TARGET");
        println!("cargo:rerun-if-changed=../macos_link.rs");
        use_arm64_chained_fixups("runx-js-worker");
        // Keep unused dynamic libraries off the authority-free worker's
        // startup path. Its actual system calls still link normally.
        println!("cargo:rustc-link-arg-bin=runx-js-worker=-Wl,-dead_strip_dylibs");
    }
    for path in read {
        println!("cargo:rerun-if-changed={}", path.display());
    }
    Ok(())
}
