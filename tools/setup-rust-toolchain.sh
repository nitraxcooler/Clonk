#!/usr/bin/env bash
#
# Install a self-contained Rust toolchain with the bare-metal target used by
# Clonk into ./.toolchain.
#
# Why this exists:
#   The system rustc is built from a source tarball and has no
#   x86_64-unknown-none standard library.  Rust ships an official compiler
#   build whose crate metadata matches the official `rust-std` component, so
#   installing both into a project-local prefix gives us a working freestanding
#   toolchain without rustup or touching the system installation.
#
# Usage:
#   tools/setup-rust-toolchain.sh
#   make RUSTC=$PWD/.toolchain/bin/rustc
#
set -euo pipefail

VERSION="${CLONK_RUST_VERSION:-1.99.1}"
HOST="${CLONK_RUST_HOST:-x86_64-unknown-linux-gnu}"
TARGET="${CLONK_RUST_TARGET:-x86_64-unknown-none}"
DIST="${CLONK_RUST_DIST:-https://static.rust-lang.org/dist}"

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
DEST="$ROOT/.toolchain"

if [ -x "$DEST/bin/rustc" ] && [ -d "$DEST/lib/rustlib/$TARGET/lib" ]; then
    echo "Rust toolchain already installed in $DEST"
    "$DEST/bin/rustc" --version
    exit 0
fi

mkdir -p "$DEST"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

fetch() {
    local name="$1"
    if [ -f "$ROOT/.toolchain-cache/$name" ]; then
        cp "$ROOT/.toolchain-cache/$name" "$tmp/$name"
        return
    fi
    echo "Downloading $name ..."
    curl -fSL --retry 3 -o "$tmp/$name" "$DIST/$name"
}

install_component() {
    local dir="$1"
    local script="$tmp/$dir/install.sh"
    if [ ! -x "$script" ]; then
        echo "error: $script missing" >&2
        exit 1
    fi
    "$script" --prefix="$DEST" --disable-ldconfig
}

echo "Installing rustc $VERSION for $HOST into $DEST"
fetch "rustc-$VERSION-$HOST.tar.xz"
tar -xf "$tmp/rustc-$VERSION-$HOST.tar.xz" -C "$tmp"
install_component "rustc-$VERSION-$HOST"

echo "Installing rust-std $VERSION for $TARGET into $DEST"
fetch "rust-std-$VERSION-$TARGET.tar.xz"
tar -xf "$tmp/rust-std-$VERSION-$TARGET.tar.xz" -C "$tmp"
install_component "rust-std-$VERSION-$TARGET"

echo "Done:"
"$DEST/bin/rustc" --version
