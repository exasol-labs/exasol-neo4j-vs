#!/usr/bin/env bash
# verify-so (plan §5.5) for dist/<arch>/libneo4j_vs.so, run inside the toolchain image of that architecture:
#   1. ELF class and machine match <arch>
#   2. the exported __exa_udf_entry_* symbols are exactly scripts/udf-entries.txt
#   3. the embedded SDK/rustc fingerprint equals rust-udf-fingerprint.txt
#   4. cargo-exasol-udf validate --deny-unknown-deps: entry points load, ABI version, glibc floor of the SLC,
#      and no dynamic dependency outside the SLC's library surface
#   scripts/verify_so.sh aarch64|x86_64
set -euo pipefail
cd "$(dirname "$0")/.."
arch="${1:?usage: verify_so.sh aarch64|x86_64}"
case "$arch" in aarch64) platform=linux/arm64 machine=AArch64 ;; x86_64) platform=linux/amd64 machine="X86-64" ;; *) exit 2 ;; esac
so="dist/$arch/libneo4j_vs.so"
[[ -f "$so" ]] || { echo "missing $so: run scripts/build_so.sh $arch" >&2; exit 1; }
toolchain="$(sed -n 's/^channel = "\(.*\)"/\1/p' rust-toolchain.toml)"
sdk="$(sed -n 's/^exasol-udf-sdk = "=\(.*\)"/\1/p' Cargo.toml)"
docker run --rm --platform "$platform" \
  -v "$PWD:/build" -v "${CARGO_HOME:-$HOME/.cargo}/registry:/usr/local/cargo/registry" -w /build \
  -e RUSTUP_TOOLCHAIN="$toolchain" -e CARGO_INSTALL_ROOT="/build/target-linux/$arch/tools/sdk-$sdk" \
  -e SO="$so" -e MACHINE="$machine" -e SDK="$sdk" -e ARCH="$arch" \
  "rust:${toolchain}-trixie" bash -euo pipefail -c '
    fail=0
    header="$(readelf -h "$SO")"
    grep -q "Class:.*ELF64" <<< "$header" && grep -q "Machine:.*$MACHINE" <<< "$header" \
      && echo "ok: ELF64 $MACHINE" || { echo "FAIL: not an ELF64 $MACHINE library" >&2; fail=1; }
    have="$(nm -D --defined-only "$SO" | awk "{print \$3}" | sed -n "s/^__exa_udf_entry_//p" | sort)"
    want="$(sort scripts/udf-entries.txt)"
    [[ "$have" == "$want" ]] && echo "ok: entry points $(echo $have)" \
      || { echo "FAIL: entry points are [$(echo $have)], expected [$(echo $want)]" >&2; fail=1; }
    fp="$(strings "$SO" | grep -oE "^[0-9]+\.[0-9]+\.[0-9]+:rustc_[0-9.]+__[0-9a-f]+_[0-9-]+_" | sort -u)"
    expected="$(tr -d "[:space:]" < rust-udf-fingerprint.txt)"
    [[ "$fp" == "$expected" ]] && echo "ok: fingerprint $fp" \
      || { echo "FAIL: fingerprint [$fp], the language container expects $expected" >&2; fail=1; }
    tool="$CARGO_INSTALL_ROOT/bin/cargo-exasol-udf"
    [[ -x "$tool" ]] || cargo install --quiet --locked cargo-exasol-udf --version "=$SDK" >/dev/null 2>&1
    if "$tool" exasol-udf validate "$SO" --deny-unknown-deps > /tmp/validate.txt 2>&1; then
      sed "s/^/ok: validate: /" /tmp/validate.txt | grep -v "^ok: validate: $" | head -8
    else
      sed "s/^/FAIL: validate: /" /tmp/validate.txt >&2; fail=1
    fi
    [[ $fail == 0 ]] && echo "verify-so $ARCH: PASS" || { echo "verify-so $ARCH: FAIL" >&2; exit 1; }
  '
