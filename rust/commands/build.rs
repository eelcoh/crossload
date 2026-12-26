//! Compiles `../../src/Main.punk` with `punk build` into `libapp.a`, generates the typed
//! `Commands` trait with `punk-project tui-commands`, and verifies the pinned punk compiler
//! version before compiling.

use std::path::{Path, PathBuf};
use std::process::Command;

/// The punk-lang release this crate targets. Override with `PUNK_VERSION_PIN` when testing a
/// different release or source checkout.
const PINNED_PUNK_VERSION: &str = "v0.1.12";

fn main() {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let project = manifest.join("../..");
    let src_dir = project.join("src");
    let app = src_dir.join("Main.punk");
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let punk = std::env::var_os("PUNK")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("punk"));
    let punk = punk_command(punk);
    let resolved = resolve_punk(&punk);

    println!("cargo:rerun-if-env-changed=PUNK");
    println!("cargo:rerun-if-env-changed=PUNK_VERSION_PIN");
    println!(
        "cargo:rerun-if-changed={}",
        project.join("punk.toml").display()
    );
    println!("cargo:rerun-if-changed={}", src_dir.display());
    if let Ok(entries) = std::fs::read_dir(&src_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("punk") {
                println!("cargo:rerun-if-changed={}", path.display());
            }
        }
    }
    if resolved.is_file() {
        println!("cargo:rerun-if-changed={}", resolved.display());
    }
    if let Some(prefix) = resolved.parent().and_then(Path::parent) {
        for dir in ["platforms/tui", "packages/json"] {
            if let Ok(entries) = std::fs::read_dir(prefix.join(dir)) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if matches!(
                        path.extension().and_then(|e| e.to_str()),
                        Some("roc" | "punk")
                    ) {
                        println!("cargo:rerun-if-changed={}", path.display());
                    }
                }
            }
        }
    }

    check_punk_version(&punk);

    let target = match std::env::var("TARGET").unwrap().as_str() {
        "x86_64-unknown-linux-gnu" => "x64glibc",
        "aarch64-unknown-linux-gnu" => "arm64glibc",
        "x86_64-unknown-linux-musl" => "x64musl",
        "aarch64-unknown-linux-musl" => "arm64musl",
        "x86_64-apple-darwin" => "x64mac",
        "aarch64-apple-darwin" => "arm64mac",
        other => panic!("punk's tui platform has no target for {other} yet"),
    };
    let archive = out.join("libapp.a");
    let status = Command::new(&punk)
        .arg("build")
        .arg(format!("--target={target}"))
        .arg(format!("--output={}", archive.display()))
        .arg(&app)
        .status()
        .unwrap_or_else(|e| {
            panic!(
                "could not run {} ({e}); install punk-lang {PINNED_PUNK_VERSION} or set PUNK",
                punk.display()
            )
        });
    assert!(status.success(), "punk build failed for {}", app.display());

    let commands = out.join("commands.rs");
    let status = Command::new(punk_project(&resolved))
        .current_dir(&project)
        .arg(&punk)
        .arg("tui-commands")
        .arg(&commands)
        .status()
        .unwrap_or_else(|e| {
            panic!(
                "could not run punk-project next to {} ({e})",
                punk.display()
            )
        });
    assert!(
        status.success(),
        "punk could not write {}",
        commands.display()
    );

    println!("cargo:rustc-link-search=native={}", out.display());
    println!("cargo:rustc-link-lib=static=app");
}

fn check_punk_version(punk: &Path) {
    let explicit_pin = std::env::var("PUNK_VERSION_PIN").ok();
    let expected = explicit_pin.as_deref().unwrap_or(PINNED_PUNK_VERSION);
    let output = Command::new(punk)
        .arg("--version")
        .output()
        .unwrap_or_else(|e| {
            panic!(
                "could not run {} --version ({e}); install punk-lang {expected} or set PUNK",
                punk.display()
            )
        });
    assert!(
        output.status.success(),
        "{} --version failed with {}",
        punk.display(),
        output.status
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let line = stdout.lines().next().unwrap_or("").trim();
    if let Some(actual) = line.strip_prefix("punk-lang ").map(str::trim) {
        if actual != expected {
            panic!(
                "punk compiler version mismatch: expected {expected}, found {actual} ({}). \
                 Install punk-lang {expected} or set PUNK to that release.",
                punk.display()
            );
        }
    } else if !(explicit_pin.is_some() && !line.is_empty() && line == expected) {
        panic!(
            "unexpected output from {} --version: {line:?} (expected \"punk-lang {expected}\"). \
             Install punk-lang {expected}, or set PUNK_VERSION_PIN to override for an in-tree build.",
            punk.display()
        );
    }
}

/// `punk build` sets `PUNK` to the compiler in `libexec`, which prints Roc's version. The
/// `bin/punk` of the same install knows punk's version (eelcoh/punk#517).
fn punk_command(punk: PathBuf) -> PathBuf {
    let command = punk
        .parent()
        .filter(|dir| dir.ends_with("libexec"))
        .map(|dir| dir.join("../bin/punk"));
    match command {
        Some(command) if command.is_file() => command,
        _ => punk,
    }
}

fn resolve_punk(punk: &Path) -> PathBuf {
    let found = if punk.components().count() > 1 {
        punk.to_path_buf()
    } else {
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
            .map(|dir| dir.join(punk))
            .find(|path| path.is_file())
            .unwrap_or_else(|| punk.to_path_buf())
    };
    found.canonicalize().unwrap_or(found)
}

fn punk_project(resolved: &Path) -> PathBuf {
    let dir = resolved.parent().unwrap_or(Path::new(".")).to_path_buf();
    let sibling = dir.join("punk-project");
    if sibling.is_file() {
        sibling
    } else {
        dir.join("../libexec/punk-project")
    }
}
