#!/usr/bin/env bash
# Shared by mise and usable directly from offline source distributions.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
action=${1:-build}
shift || true
image=${CROSSLOAD_BUILD_IMAGE:-localhost/xteink-build}
if [[ $action == container-image ]]; then
    if [[ $(uname -s) != Linux ]]; then
        echo 'Container builds are Linux-only; use the native backend on macOS.' >&2
        exit 1
    fi
    exec podman build -f scripts/Containerfile.build -t "$image" . "$@"
fi
backend=${CROSSLOAD_BUILD_BACKEND:-auto}
if [[ $backend == auto ]]; then
    if command -v cargo >/dev/null 2>&1; then backend=native
    elif [[ $(uname -s) == Linux ]] && command -v podman >/dev/null 2>&1; then backend=container
    else
        echo 'Install rustup and native build tools, or use Podman on Linux. See README.md.' >&2
        exit 1
    fi
fi
case "$backend" in
    native) ;;
    container)
        if [[ $(uname -s) != Linux ]]; then
            echo 'Container builds are Linux-only; use the native backend on macOS.' >&2
            exit 1
        fi
        if ! podman image exists "$image"; then
            echo 'Build the image first: mise run container:build' >&2
            exit 1
        fi
        ;;
    *) echo 'CROSSLOAD_BUILD_BACKEND must be auto, native or container' >&2; exit 1 ;;
esac
# Runs a command in the project's folder $1: Cargo's workspace is rust/.
invoke_in() {
    local folder=$1
    shift
    if [[ $backend == native ]]; then
        (cd "$folder" && "$@")
    else
        podman run --rm --userns=keep-id --security-opt label=disable \
            -v "$PWD:/work" -w "/work/$folder" -e CARGO_HOME=/work/rust/target/cargo-home \
            "$image" "$@"
    fi
}
case "$action" in
    build) invoke_in rust cargo build --release --locked "$@" ;;
    fmt) invoke_in rust cargo fmt --all "$@" ;;
    lint) invoke_in rust cargo clippy --all-targets --locked -- -D warnings "$@" ;;
    test) invoke_in rust cargo test --locked "$@" ;;
    check)
        if [[ $# != 0 ]]; then echo 'check takes no arguments' >&2; exit 1; fi
        cmp rust/rust-toolchain.toml .punk/host/rust-toolchain.toml
        invoke_in rust bash -c 'cargo fmt --all -- --check && cargo clippy --all-targets --locked -- -D warnings && cargo test --locked && cargo build --release --locked'
        ;;
    package) invoke_in . python3 scripts/package.py "$@" ;;
    install)
        # Building may happen in a container; installing never does.
        if [[ $# -gt 1 ]]; then
            echo 'install takes at most one destination directory' >&2
            exit 1
        fi
        destination=${1:-${CROSSLOAD_INSTALL_DIR:-$HOME/.local/bin}}
        invoke_in rust cargo build --release --locked
        mkdir -p "$destination"
        install -m 755 rust/target/release/crossload "$destination/crossload"
        # The former command name: the same program.
        ln -sfn crossload "$destination/xteink"
        echo "Installed crossload (and the xteink compatibility command) in $destination"
        case ":$PATH:" in
            *":$destination:"*) ;;
            *) echo "Add it to your PATH: export PATH=\"$destination:\$PATH\"" >&2 ;;
        esac
        "$destination/crossload" --version
        ;;
    run)
        # Devices, networking, activation and TUI always run on the host.
        invoke_in rust cargo build --release --locked
        # Cargo reads a relative CARGO_TARGET_DIR from rust/, where it ran.
        target=target
        if [[ $backend == native ]]; then target=${CARGO_TARGET_DIR:-target}; fi
        if [[ $target != /* ]]; then target=rust/$target; fi
        exec "$target/release/crossload" "$@"
        ;;
    *) echo "Unknown build task: $action" >&2; exit 1 ;;
esac
