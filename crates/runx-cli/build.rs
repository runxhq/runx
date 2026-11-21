//! Link the native macOS CLI without eagerly initializing its TLS frameworks.

// Cargo reads build instructions on stdout.
#![allow(clippy::print_stdout)]

use std::env;
use std::path::PathBuf;
use std::process::Command;

const DELAY_TLS: &str =
    "-Wl,-dead_strip_dylibs,-delay_framework,CoreFoundation,-delay_framework,Security";

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    for key in ["MACOSX_DEPLOYMENT_TARGET", "RUSTC_LINKER", "SDKROOT"] {
        println!("cargo:rerun-if-env-changed={key}");
    }
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }
    // The linker and deployed OS must both support delayed initialization.
    // Preserve the default deployment target and the link on older builds.
    let minimum = env::var("MACOSX_DEPLOYMENT_TARGET")
        .ok()
        .and_then(|version| version.split('.').next()?.parse::<u32>().ok());
    if minimum.is_some_and(|version| version >= 15) && linker_supports_delay() {
        println!("cargo:rustc-link-arg-bin=runx={DELAY_TLS}");
    }
}

fn linker_supports_delay() -> bool {
    let Some(out_dir) = env::var_os("OUT_DIR").map(PathBuf::from) else {
        return false;
    };
    let source = out_dir.join("delay-framework.c");
    if std::fs::write(&source, "int main(void) { return 0; }\n").is_err() {
        return false;
    }
    Command::new(env::var_os("RUSTC_LINKER").unwrap_or_else(|| "cc".into()))
        .arg(source)
        .arg(DELAY_TLS)
        .arg("-o")
        .arg(out_dir.join("delay-framework"))
        .output()
        .is_ok_and(|result| result.status.success())
}
