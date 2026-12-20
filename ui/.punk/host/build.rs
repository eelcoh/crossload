//! Compiles `../../src/Main.punk` with `punk build` into `libapp.a`, generates the typed
//! `Commands` trait with `punk-project tui-commands`, and verifies the pinned punk compiler
//! version before compiling.

use std::path::{Path, PathBuf};
use std::process::Command;

/// The punk-lang release this crate targets once v0.1.10 ships (Element.table + overlays).
/// Override with `PUNK_VERSION_PIN` when building against a source checkout of `eelcoh/punk`.
const PINNED_PUNK_VERSION: &str = "v0.1.10";

fn main() {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let punk_repo = manifest.join("../../../../punk");
    let project = manifest.join("../..");
    let app = project.join("src/Main.punk");
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let punk = std::env::var_os("PUNK")
        .map(PathBuf::from)
        .unwrap_or_else(|| punk_repo.join("zig-out/bin/punk"));

    println!("cargo:rerun-if-env-changed=PUNK");
    println!("cargo:rerun-if-env-changed=PUNK_VERSION_PIN");
    println!("cargo:rerun-if-changed={}", app.display());
    println!(
        "cargo:rerun-if-changed={}",
        project.join("punk.toml").display()
    );
    println!("cargo:rerun-if-changed={}", punk.display());
    for dir in ["platforms/tui", "packages/json"] {
        if let Ok(entries) = std::fs::read_dir(punk_repo.join(dir)) {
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
                "could not run {} ({e}); build eelcoh/punk with `zig build`, or set PUNK",
                punk.display()
            )
        });
    assert!(status.success(), "punk build failed for {}", app.display());

    let commands = out.join("commands.rs");
    let status = Command::new(punk_project(&punk))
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
                 Install punk-lang {expected}, or set PUNK_VERSION_PIN={actual} to override.",
                punk.display()
            );
        }
    } else if line != expected {
        panic!(
            "unrecognized punk compiler version: expected {expected}, found {line:?} ({}). \
             Install punk-lang {expected}, or set PUNK_VERSION_PIN={line:?} to override.",
            punk.display()
        );
    }
}

fn punk_project(punk: &Path) -> PathBuf {
    let found = if punk.components().count() > 1 {
        punk.to_path_buf()
    } else {
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
            .map(|dir| dir.join(punk))
            .find(|path| path.is_file())
            .unwrap_or_else(|| punk.to_path_buf())
    };
    let real = found.canonicalize().unwrap_or(found);
    let dir = real
        .parent()
        .unwrap_or(Path::new("."))
        .to_path_buf();
    let sibling = dir.join("punk-project");
    if sibling.is_file() {
        sibling
    } else {
        dir.join("../libexec/punk-project")
    }
}
