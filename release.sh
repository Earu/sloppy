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
rustup target add x86_64-unknown-linux-gnu aarch64-unknown-linux-gnu aarch64-apple-darwin x86_64-apple-darwin \
    x86_64-pc-windows-gnu aarch64-pc-windows-gnullvm

rm -rf "$out"
mkdir -p "$out"
build() {
    cargo zigbuild --release --target "$1"
    cp "target/${1%.2.31}/release/sloppy$3" "$out/sloppy-$2$3"
}
build x86_64-unknown-linux-gnu.2.31 x86_64-linux
build aarch64-unknown-linux-gnu.2.31 aarch64-linux
build aarch64-apple-darwin aarch64-macos
build x86_64-apple-darwin x86_64-macos
build x86_64-pc-windows-gnu x86_64-windows .exe
build aarch64-pc-windows-gnullvm aarch64-windows .exe

if gh release view "$tag" --repo "$repo" >/dev/null 2>&1; then
    gh release upload "$tag" "$out"/* --repo "$repo" --clobber
else
    gh release create "$tag" "$out"/* --repo "$repo" --title "$tag" --notes "sloppy $version"
fi
