# Releasing

Releases are built locally into `dist/`. Nothing is tagged, uploaded or published by these steps; where the
release goes afterwards (a GitHub release, an internal bucket, the starter kit's artifact cache) is a separate
decision.

## Prepare

1. Set the version in `Cargo.toml` (`[workspace.package] version`) and run `cargo check` so `Cargo.lock`
   follows. `NEO4J_VS_VERSION()` reports this version.
2. Add a `## [VERSION] - YYYY-MM-DD` section to `CHANGELOG.md`. Packaging refuses a version without one.
3. Confirm that `rust-udf-fingerprint.txt`, the exact `exasol-udf-sdk` pin and `rust-toolchain.toml` describe
   the target Rust language container (operations guide, §6).

## Gate

All of these must pass on the release source:

| Command | Needs |
|---|---|
| `make quality` | nothing but the toolchains |
| `make e2e` and `make e2e-suites` (differential, catalogue, performance, the Exasol bug probe) | a local Exasol and the Neo4j test servers |
| `make e2e-max-rows` (with `NEO4J_E2E_ADDRESS`, `NEO4J_E2E_PASSWORD`) | a Neo4j test server |
| `python -I examples/esv/run.py --drop` | the above, plus the Semantic Views add-on |

Record the results (counts, timings) in the release notes.

## Build and package

```bash
make release
```

This builds `libneo4j_vs.so` for x86_64 and aarch64 in the toolchain image (`scripts/build_so.sh`; the other
architecture runs under Docker emulation and takes longer), verifies each (`scripts/verify_so.sh`: ELF
machine, the exact entry points, the embedded fingerprint, `cargo exasol-udf validate --deny-unknown-deps`),
then packages (`scripts/package_release.sh`):

```
dist/neo4j-vs-VERSION/
  linux-x86_64/libneo4j_vs.so
  linux-aarch64/libneo4j_vs.so
  install.sql  rust-udf-fingerprint.txt  CHANGELOG.md  LICENSE
  docs/user-guide.md  docs/operations.md  docs/security-review.md
  SHA256SUMS
dist/neo4j-vs-VERSION.tar.gz  (+ .sha256)
```

## Check the package

```bash
cd dist/neo4j-vs-VERSION && shasum -a 256 -c SHA256SUMS
```

Then install the library for the local database's architecture from the package, not from `dist/<arch>`,
and call `NEO4J_VS_VERSION()`: it must report the new version.
