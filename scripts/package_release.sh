#!/usr/bin/env bash
# Packages a local release from libraries that build_so.sh built and verify_so.sh passed:
#   dist/neo4j-vs-<version>/
#     linux-x86_64/libneo4j_vs.so, linux-aarch64/libneo4j_vs.so   (the BucketFS file name stays libneo4j_vs.so)
#     install.sql, rust-udf-fingerprint.txt, CHANGELOG.md, LICENSE, docs/{user-guide,operations,security-review}.md
#     SHA256SUMS                                                   (every file above)
#   dist/neo4j-vs-<version>.tar.gz + .sha256
# Refuses to package when the CHANGELOG has no "## [<version>]" section or a library is missing.
#   scripts/package_release.sh            (make release builds, verifies and then calls this)
set -euo pipefail
cd "$(dirname "$0")/.."
version="$(sed -n '/^\[workspace.package\]/,/^\[/s/^version = "\(.*\)"/\1/p' Cargo.toml)"
[[ -n "$version" ]] || { echo "no workspace version in Cargo.toml" >&2; exit 1; }
grep -q "^## \[$version\]" CHANGELOG.md || { echo "CHANGELOG.md has no '## [$version]' section" >&2; exit 1; }
name="neo4j-vs-$version"
out="dist/$name"
rm -rf "$out" "dist/$name.tar.gz" "dist/$name.tar.gz.sha256"
for arch in x86_64 aarch64; do
  so="dist/$arch/libneo4j_vs.so"
  [[ -f "$so" ]] || { echo "missing $so: run make build-so verify-so ARCH=$arch" >&2; exit 1; }
  (cd "dist/$arch" && shasum -a 256 -c libneo4j_vs.so.sha256 >/dev/null) \
    || { echo "$so does not match its .sha256: rebuild it" >&2; exit 1; }
  mkdir -p "$out/linux-$arch"
  cp "$so" "$out/linux-$arch/libneo4j_vs.so"
done
mkdir -p "$out/docs"
cp sql/install.sql rust-udf-fingerprint.txt CHANGELOG.md LICENSE "$out/"
cp docs/user-guide.md docs/operations.md docs/security-review.md "$out/docs/"
(cd "$out" && find . -type f ! -name SHA256SUMS | sed 's|^\./||' | LC_ALL=C sort | xargs shasum -a 256 > SHA256SUMS)
COPYFILE_DISABLE=1 tar -C dist -czf "dist/$name.tar.gz" "$name"
(cd dist && shasum -a 256 "$name.tar.gz" > "$name.tar.gz.sha256")
echo "packaged $out ($(wc -l < "$out/SHA256SUMS" | tr -d ' ') files) and dist/$name.tar.gz"
