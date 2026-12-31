#!/bin/sh
# Cross-compiles the Windows app from macOS or Linux (needs mingw-w64).
set -eu
cd "$(dirname "$0")/.."
# Keep the builder's home folder name out of the binary. The encoded form
# (separated by 0x1f) also works when the path contains spaces.
CARGO_ENCODED_RUSTFLAGS=$(printf -- '--remap-path-prefix=%s=/build\037--remap-path-prefix=%s=/src' "$HOME" "$PWD")
export CARGO_ENCODED_RUSTFLAGS
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
cargo build --release --target x86_64-pc-windows-gnu -p colormetr-desktop
mkdir -p dist
cp target/x86_64-pc-windows-gnu/release/ColorMetr.exe "dist/ColorMetr-$version-x64.exe"
echo "dist/ColorMetr-$version-x64.exe"
