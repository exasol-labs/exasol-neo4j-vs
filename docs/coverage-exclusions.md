# Coverage exclusions

Code is excluded from coverage only with `#[cfg_attr(coverage_nightly, coverage(off))]`, and only where listed here
with a reason. `scripts/check_coverage_exclusions.sh` fails CI on any exclusion not in this table.

| File | Item | Reason |
|---|---|---|
| `crates/neo4j-vs-udf/src/lib.rs` | `mod entry` | The `#[exasol_udf]` shims are `extern "C"` functions only Exasol calls. Each entry body is one call into a covered function; the e2e smoke test calls them in a real database. |
| `crates/neo4j-vs-bolt/src/neo4rs_driver.rs` | `Neo4rs::scan` | The network part of a scan: runtime, connect, `execute_read`, the row loop and the deadline. It needs a Neo4j server, so `make neo4j-it` runs it against a live server (`crates/neo4j-vs-bolt/tests/neo4j_live.rs`): CI on every PR against Neo4j 5.26 and 2026.x, nightly against Aura when enabled, and by hand against 4.4 and a TLS server (`bolt+s://…?ca=…`). Everything it calls (options, parameters, row values, errors) is covered. |
