//! Link the native macOS CLI without eagerly initializing its TLS frameworks.

// Cargo reads build instructions on stdout.
#![allow(clippy::print_stdout)]
#![expect(
    clippy::disallowed_methods,
    reason = "a build script reads what cargo sets for it"
)]

use std::env;
use std::path::PathBuf;
use std::process::Command;

include!("../macos_link.rs");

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
    println!("cargo:rerun-if-changed=../macos_link.rs");
    use_arm64_chained_fixups("runx");
    // The extended LC_LOAD_DYLIB retains the legacy name and version fields.
    // Newer loaders honor the delay flag. Older loaders load it normally.
    // Keep the configured deployment target and skip unsupported linkers.
    if linker_supports_delay() {
        println!("cargo:rustc-link-arg-bin=runx={DELAY_TLS}");
    }
}

fn linker_supports_delay() -> bool {
    let Some(out_dir) = env::var_os("OUT_DIR").map(PathBuf::from) else {
        return false;
    };
    let arch = match env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("aarch64") => "arm64",
        Ok("x86_64") => "x86_64",
        _ => return false,
    };
    let source = out_dir.join("delay-framework.c");
    if std::fs::write(
        &source,
        "#include <Security/Security.h>\n\
         int main(void) {\n\
             SecPolicyRef policy = SecPolicyCreateSSL(1, NULL);\n\
             if (!policy) return 1;\n\
             CFRelease(policy);\n\
             return 0;\n\
         }\n",
    )
    .is_err()
    {
        return false;
    }
    Command::new(env::var_os("RUSTC_LINKER").unwrap_or_else(|| "cc".into()))
        .args(["-arch", arch])
        .arg(source)
        .arg(DELAY_TLS)
        .arg("-o")
        .arg(out_dir.join("delay-framework"))
        .output()
        .is_ok_and(|result| result.status.success())
}
