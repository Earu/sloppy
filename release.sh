#!/bin/sh
set -eu

cd "$(dirname "$0")"
version=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -1)
tag="sloppy-v$version"
repo=${SLOPPY_RELEASES:-Earu/sloppy}
out=target/dist

for cmd in zig cargo-zigbuild gh; do
    command -v "$cmd" >/dev/null || { echo "missing $cmd" >&2; exit 1; }
done
rustup target add x86_64-unknown-linux-gnu aarch64-unknown-linux-gnu aarch64-apple-darwin

rm -rf "$out"
mkdir -p "$out"
cargo zigbuild --release --target x86_64-unknown-linux-gnu.2.31
cargo zigbuild --release --target aarch64-unknown-linux-gnu.2.31
cargo zigbuild --release --target aarch64-apple-darwin
cp target/x86_64-unknown-linux-gnu/release/sloppy "$out/sloppy-x86_64-linux"
cp target/aarch64-unknown-linux-gnu/release/sloppy "$out/sloppy-aarch64-linux"
cp target/aarch64-apple-darwin/release/sloppy "$out/sloppy-aarch64-macos"

if gh release view "$tag" --repo "$repo" >/dev/null 2>&1; then
    gh release upload "$tag" "$out"/* --repo "$repo" --clobber
else
    gh release create "$tag" "$out"/* --repo "$repo" --title "$tag" --notes "sloppy $version"
fi
