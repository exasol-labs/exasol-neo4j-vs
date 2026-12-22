# Changelog

All notable changes to the Neo4j virtual schema for Exasol. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); versions follow semantic versioning.

## [Unreleased]

## [0.1.1] - 2026-12-22

### Fixed

- A pattern in `PATTERNS` with a block comment that starts `/*/` was refused as a write clause when the
  comment's text held one (`(a) /*/ SET a.x = 1 */ RETURN a`): the `*` of `/*/` was taken as the start of
  the closing `*/`. It belongs to the opening, and the comment now ends at the next `*/`.

### Changed

- CI: the fuzz jobs pass the compiler's host target to `cargo fuzz`, and the jobs that need a local Exasol
  run only when the repository variable `EXASOL_RUNNER` is `true`.
- Mutation testing (`cargo mutants`, nightly) now gates: every mutant of `neo4j-vs-core` and `neo4j-vs-bolt`
  must be caught, apart from the reasoned exceptions in `.cargo/mutants.toml`.

## [0.1.0] - 2026-12-18

First release. One Rust library, `libneo4j_vs.so`, for linux-x86_64 and linux-aarch64, holding the adapter
(`NEO4J_ADAPTER`), the scan (`NEO4J_SCAN`) and `NEO4J_VS_VERSION`. Built for the Rust language container
0.36.0 (`0.36.0:rustc_1.100.1__20ddd0171_2026-11-25_`, Rust 1.100.1), with neo4rs 0.9.0-rc.12.

### Added

- **Tables from Neo4j's schema:** `N_<LABEL>`, `R_<TYPE>`, `N_ANY`, `R_ANY`, list tables
  `L_<LABEL>_<PROPERTY>` (columns `NODE_ID`, `POS`, `ITEM`), and undirected tables `U_<TYPE>`
  (`UNDIRECTED_TABLES`). Column names never need quotes: a property named after an Exasol reserved word gets
  `P_` in front (`date` → `P_DATE`).
- **Pattern tables and procedure tables** (`PATTERNS`): variable-length and shortest paths, ontology closure,
  APOC and GDS calls. Depth filters on `HOPS` become Cypher length bounds. `PATTERNS` is checked when it is
  set and at every refresh: a write clause, a Cypher syntax error, an unknown procedure or a name that
  collides with a generated table refuses the statement and names the pattern.
- **Join pushdown:** inner, left, right and full outer joins of any arity, filters, `GROUP BY`/`HAVING`
  (two-phase for grouping on functions), `ORDER BY`, `LIMIT`/`OFFSET`, compiled into one Cypher statement.
  The fallback ladder cypher → split → tables → empty means a valid query never fails.
- **The semantic contract S1–S13:** Exasol's answers for empty strings, NaN, empty sums, NULL ordering, `IN`
  lists, result types, `LIKE`, relationship reuse, lists and the other documented differences. List and
  mixed-type properties are shown as text, and Exasol evaluates filters and aggregates on that text.
- **Comments on every table and column**, in `EXA_ALL_TABLES` and `EXA_ALL_COLUMNS`: what each one is in
  Neo4j, why a column was renamed, when a property is shown as text, and that element IDs are not keys.
- **Properties** `TYPE_OVERRIDES`, `JOIN_PUSHDOWN = 'OFF'` (diagnostics) and `SCAN_UDF`, and the CONNECTION
  address options `ca`, `ssc`, `timeout_ms`, `fetch` and `max_rows`.
- **`install.sql`** takes the BucketFS directory (`${BUCKET_PATH}`) and the language-container alias
  (`${LANGUAGE}`), so the library can run next to an older Rust container.
- **Documentation:** user guide, operations guide, security review, and a tested Semantic Views example
  (`examples/esv`).

### Security

- Scans run in read transactions, so Neo4j refuses writes, even from `PATTERNS`.
- `max_rows`: a scan that would return more rows fails instead of loading an unbounded result.
- Errors never contain the CONNECTION's password or address.
- Analysts need only `SELECT` on the virtual schema. `install.sql` warns against granting `EXECUTE` on the
  scan together with `ACCESS` on the CONNECTION, which would allow arbitrary read-only Cypher.

### Known issues

- An Exasol core bug: `COUNT(*)` over a `UNION ALL` that contains a virtual table loses the session.
  Workaround in the user guide, §6.
- Exasol does not push joins with local tables into a virtual schema: use `IN` lists for small key sets.
- The scan deadline is enforced by the client only: neo4rs 0.9 cannot send a transaction timeout in read
  mode. Set `db.transaction.timeout` on the server as well.
