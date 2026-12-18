#!/usr/bin/env bash
# Release build of libneo4j_vs.so for one Linux architecture, in the language container's toolchain image
# (rust:<toolchain>-trixie: same rustc as the container's fingerprint, glibc floor of the SLC).
#   scripts/build_so.sh aarch64|x86_64      ->  dist/<arch>/libneo4j_vs.so (+ .sha256)
# On a host of the other architecture Docker emulates it (slow, but the same toolchain and output).
set -euo pipefail
cd "$(dirname "$0")/.."
arch="${1:?usage: build_so.sh aarch64|x86_64}"
case "$arch" in aarch64) platform=linux/arm64 ;; x86_64) platform=linux/amd64 ;; *) echo "unknown arch $arch" >&2; exit 2 ;; esac
toolchain="$(sed -n 's/^channel = "\(.*\)"/\1/p' rust-toolchain.toml)"
docker run --rm --platform "$platform" \
  -v "$PWD:/build" -v "${CARGO_HOME:-$HOME/.cargo}/registry:/usr/local/cargo/registry" -w /build \
  -e CARGO_TARGET_DIR="/build/target-linux/$arch" -e RUSTUP_TOOLCHAIN="$toolchain" \
  "rust:${toolchain}-trixie" cargo build --locked --release -p neo4j-vs-udf
mkdir -p "dist/$arch"
cp "target-linux/$arch/release/libneo4j_vs.so" "dist/$arch/libneo4j_vs.so"
(cd "dist/$arch" && shasum -a 256 libneo4j_vs.so > libneo4j_vs.so.sha256)
echo "built dist/$arch/libneo4j_vs.so ($(cut -c1-16 "dist/$arch/libneo4j_vs.so.sha256")…)"
