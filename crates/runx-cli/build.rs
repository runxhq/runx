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
    if let Err(why) = carry_app() {
        println!("cargo::error={why}");
        return;
    }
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

/// The app runx serves at `/app/`, carried in runx: every file of the built
/// app `RUNX_APP_DIR` names (`apps/app/dist` once `pnpm --dir apps/app build`
/// ran), written to `app.rs` for the binary to include. A release sets it; a
/// build that doesn't carries no app, and one naming a directory that holds
/// no built app fails rather than ship without it.
fn carry_app() -> Result<(), String> {
    println!("cargo:rerun-if-env-changed=RUNX_APP_DIR");
    let out_dir = env::var_os("OUT_DIR")
        .map(PathBuf::from)
        .ok_or("cargo sets OUT_DIR for a build script")?;
    let mut files = Vec::new();
    if let Some(app) = env::var_os("RUNX_APP_DIR").map(PathBuf::from) {
        println!("cargo:rerun-if-changed={}", app.display());
        let app = app
            .canonicalize()
            .map_err(|error| format!("RUNX_APP_DIR {}: {error}", app.display()))?;
        app_files(&app, &app, &mut files)?;
        if !files.iter().any(|(path, _)| path == "index.html") {
            return Err(format!(
                "RUNX_APP_DIR {} holds no built app: run `pnpm --dir apps/app build` first",
                app.display()
            ));
        }
    }
    files.sort();
    let mut carried = String::from("&[\n");
    for (path, file) in files {
        carried.push_str(&format!(
            "    runx_runtime::link::AppFile {{ path: {path:?}, bytes: include_bytes!({:?}) }},\n",
            file.display().to_string()
        ));
    }
    carried.push(']');
    std::fs::write(out_dir.join("app.rs"), carried)
        .map_err(|error| format!("writing app.rs: {error}"))
}

/// Each file under `dir`, by its path within `app` written with `/`.
fn app_files(
    app: &std::path::Path,
    dir: &std::path::Path,
    files: &mut Vec<(String, PathBuf)>,
) -> Result<(), String> {
    let reading = |error: std::io::Error| format!("reading {}: {error}", dir.display());
    for entry in std::fs::read_dir(dir).map_err(reading)? {
        let path = entry.map_err(reading)?.path();
        if path.is_dir() {
            app_files(app, &path, files)?;
        } else if let Ok(relative) = path.strip_prefix(app) {
            let relative = relative
                .components()
                .map(|part| part.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            files.push((relative, path));
        }
    }
    Ok(())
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
