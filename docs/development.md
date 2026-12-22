# Development guide

This guide is for people who change the Neo4j virtual schema itself: one Rust library, `libneo4j_vs.so`, that holds the adapter and the scan UDF. How the product behaves is in the [user guide](user-guide.md) and the [operations guide](operations.md).

## Layout

| Path | What |
|---|---|
| `crates/neo4j-vs-core` | The pushdown compiler. It is pure: no I/O, no async, `#![forbid(unsafe_code)]`. It depends only on serde, serde_json and thiserror. Modules: `request` (the adapter protocol), `catalog` (tables from Neo4j's schema, `PATTERNS`, type overrides), `semantics` (rules S1–S7), `cypher` (the Cypher IR and escaping), `plan` (the join compiler), `fallback` (the split and per-table strategies and the generated SQL), `capabilities`, `adapter` (every adapter request: property validation, discovery as an injected closure, the responses). |
| `crates/neo4j-vs-bolt` | Neo4j access through neo4rs `=0.9.0-rc.12`: `ConnectionOptions` (the CONNECTION address options `ca`, `ssc`, `timeout_ms`, `fetch` and `max_rows`); the `Driver` trait and its neo4rs implementation `Neo4rs`; `Param` (query parameters from SQL values); `Value` (result values); `convert` (a value into its EMITS column type) and `text` (the Java driver's `Value.toString()`, rule S11). |
| `crates/neo4j-vs-udf` | The `cdylib` with the Exasol entry points `NEO4J_VS_VERSION`, `NEO4J_SCAN` and `NEO4J_ADAPTER`. The entry shims are glue. The bodies are `scan::run` and `adapter::call`; each takes the driver as a parameter, so tests run them on a fake. `adapter::call` adds discovery (Neo4j's two `db.schema.*TypeProperties` procedures) to `core::adapter::answer`. |
| `crates/neo4j-vs-testkit` | Dev only. Proptest strategies; a small property graph (`model`); a request generator (`requests`); reference evaluators with Cypher semantics (`cypher_eval`) and with Exasol semantics (`sql_eval`); and the equivalence check (`equivalence`: every strategy returns what Exasol would return). |
| `fuzz/` | cargo-fuzz targets, the corpus and the dictionaries. It is a separate workspace that builds on the pinned nightly. |
| `tests/e2e/` | Tests against a live Exasol: `smoke.py` installs the library (`sql/install.sql`) and calls `NEO4J_VS_VERSION`; `capture_scan_values.py` records the scan fixture (below); `JavaText.java` writes the Java text corpus (below); `adapter_e2e.py` creates, refreshes and alters a virtual schema (below); the end-to-end suites and the graph loaders ("End-to-end suites" below). |
| `sql/install.sql` | The installation script. `${BUCKET_PATH}` is the BucketFS directory that holds the library; `${LANGUAGE}` the script-language alias of the matching Rust container (`smoke.py` reads it from `NEO4J_VS_LANGUAGE`, default `RUST`; set it when your database runs the container under another alias, operations guide §6). |
| `examples/esv/` | A Semantic Views model over the graph (`run.py --drop` creates, queries and removes it). |
| `docs/` | This guide; the [user guide](user-guide.md), the [operations guide](operations.md), the [security review](security-review.md) and [releasing](releasing.md). |
| `scripts/` | The gate scripts. Every Makefile target calls one of them. |

## Toolchains and tools

- **Release builds** use `rust-toolchain.toml`: 1.100.1, which must match the language container's fingerprint in `rust-udf-fingerprint.txt` (SDK and container 0.36.0). A newer rustc is not usable until a container release is built with it: the container refuses any other rustc at load time. Moving to another container is described under "Building for another language container" below.
- **Coverage and fuzzing** use `nightly-2026-12-17` with `llvm-tools`. The `#[coverage(off)]` attribute is unstable on stable Rust, which is why these need nightly.
- **Tools**, with the versions CI uses:
  - `cargo-llvm-cov` 0.9.4. Earlier versions cannot read this nightly's build layout and report 0 %.
  - `cargo-deny` 0.22.3
  - `cargo-machete` 0.10.1
  - `cargo-fuzz` 0.13.2
  - `cargo-mutants` 27.1.0
  - `zizmor` 1.33.1, the GitHub Actions audit
  - `ruff` 0.17.8 and `mypy` 2.5.0, run through `uvx` (uv 0.14), for the Python in `tests/e2e`, `examples` and `scripts`
- **CI actions** are pinned by commit SHA. Dependabot proposes updates weekly, once a release is a week old (`.github/dependabot.yml`); the tool versions above are updated by hand, in the workflows and here.
- **Linux builds** run in Docker, in the `rust:<toolchain>-trixie` image (`rust:1.100.1-trixie`), whose rustc is the one in `rust-toolchain.toml`.

## The gates

| Command | What it checks |
|---|---|
| `make quality` | everything below that needs no database |
| `make lint-workflows lint-python lint-types` | the workflows' security audit (zizmor: template injection, persisted credentials, unpinned actions), the Python lint (`ruff.toml`) and its type check (mypy, `mypy.ini`: default checking, not `--strict`). CI runs no end-to-end suite without an Exasol runner, so these are the only checks its Python gets there. `lint-types` needs an interpreter with pyexasol: pass the starter kit's as `PYTHON=…`. |
| `make fmt clippy docs` | `rustfmt`; clippy with `pedantic` and the deny list in `Cargo.toml`, `-D warnings`; rustdoc with `-D warnings` |
| `make test` | unit, golden and property tests. Golden snapshots are under `crates/*/tests/snapshots`. Review changes with `cargo insta review`; `CI=true` stops insta from writing them silently. |
| `make coverage` | instrumented tests, then the ratchet against `coverage-baseline.toml` (per crate: lines, functions and regions of `src/`, as the union over all test binaries) |
| `make coverage-update` | raises the floors to today's numbers. It never lowers them. Commit the file. |
| `make baseline-check BASE=origin/main` | fails if a floor was lowered or removed. On a PR, the label `coverage-lowered` (a CODEOWNER decision, with the reason written in the PR) allows it. |
| `make deny machete layering exclusions` | supply chain (`deny.toml`), unused dependencies, the crate layering rules, and the listed coverage exclusions (`docs/coverage-exclusions.md`) |
| `make fuzz-replay`, `make fuzz` | replays the corpus (every PR); fuzzes for 30 minutes per target (nightly), with `-timeout=10` per input. Each nightly run starts from the corpus the previous one grew (an Actions cache over the committed corpus); a finding lands in `fuzz/artifacts/` and becomes a seed in `fuzz/corpus/<target>/` with its fix. Targets: `identifier_escape`, `connection_options`, `pushdown_parse`, `compile`, `compile_vs_reference`, `patterns_property`, `like_to_regex`, `bolt_to_exasol`, `adapter_call`. Run one with `make fuzz FUZZ_TARGETS=compile FUZZ_SECONDS=60`. |
| `make mutants-diff BASE=origin/main`, `make mutants` | mutation testing of `neo4j-vs-core` and `neo4j-vs-bolt`. Every PR runs the mutants in the lines it changes (`mutants-diff`); the nightly job runs all of them in four shards (`make mutants MUTANTS_SHARD=k/4`, k from 0). every mutant of the compiler and the driver code must make a test fail. The exceptions are in `.cargo/mutants.toml`, each with its reason: mutants that cannot change an answer, mutants that only loop forever (a timeout outranks a missed mutant in cargo-mutants' exit code, so it would hide one), and the network part of the scan. A new exception needs the same care as a coverage exclusion. Results go to `mutants.out/` (`missed.txt`, `timeout.txt`). |
| `make build-so verify-so ARCH=aarch64\|x86_64` | builds the release library, then checks it: ELF architecture, the entry points in `scripts/udf-entries.txt`, the SDK fingerprint, and `cargo-exasol-udf validate --deny-unknown-deps` |
| `make neo4j-it NEO4J_TEST_URI=… NEO4J_TEST_PASSWORD=…` | the driver tests against a real Neo4j (`crates/neo4j-vs-bolt/tests/neo4j_live.rs`): escaped identifiers round-trip; parameters of every type arrive typed; values of every kind read as the Java driver writes them; small fetch sizes; the deadline; a wrong password; Cypher errors. Options go in the URI (`bolt+s://host:7687?ca=/path/ca.crt`). `NEO4J_TEST_SLOW=1` also waits out neo4rs's 60 s connect retry to see Neo4j's own login error. It also runs the adapter's discovery against the server (`crates/neo4j-vs-udf/tests/neo4j_live.rs`): it writes a few `P4…` nodes, reads the catalog, and deletes them. |
| `make e2e ARCH=…` | installs the library into the starter kit's Exasol and smoke-tests it |
| `make e2e-adapter` | after `make e2e`: the adapter on the fixture graph (`tests/e2e/adapter_e2e.py`). It creates `NEO4J_E2E` with the properties of the reference prototype's virtual schema `NEO_RS`. The checks: the catalog equals `NEO_RS`'s; queries agree; `REFRESH` and `REFRESH TABLES` work; `SET` works for each property; refused changes leave the schema as it was; `DROP` works. It needs `NEO_RS`, which only the unpublished reference prototype creates, and the `NEO4J_READER` connection, so CI does not run it. |
| `make e2e-graph`, `make e2e-suites` | the end-to-end suites on the test graphs (see "End-to-end suites") |

## Compiler tests

Several tests compare with a Python reference prototype written before the Rust adapter. Its captured output is in `crates/neo4j-vs-core/tests/fixtures/prototype/` and the other fixtures, so the tests run without it; the prototype itself is not published.

| Test | What it holds |
|---|---|
| `crates/neo4j-vs-core/tests/prototype_parity.rs` | the 657 captured prototype pushdowns compile to the prototype's SQL byte for byte, except the listed, explained exceptions (snapshot `prototype_parity__prototype_exceptions.snap`) and the listed improvements over the prototype (`prototype_parity__p6_improvements.snap`, 141 entries). An improvement must use a better strategy, or the same one with two-phase grouping or a bounded variable-length relationship, and each entry carries its reason. The strategy mix is pinned: 616 cypher, 41 tables (the prototype: 492 cypher, 123 split, 42 tables). |
| `crates/neo4j-vs-core/tests/properties.rs` | the compiler's nine invariants: (1) every request gets an answer; (2) literals are always parameters; (3) one column per select item, with Exasol's types; (4) no variable is read before it is bound; (5) the result does not depend on the order of join equalities; (6) tables are matched in a safe order; (7) names are escaped exactly once; (8) every strategy returns Exasol's answer; (9) requests round-trip through JSON. `PROPTEST_CASES=500000 cargo test --release -p neo4j-vs-core --test properties` runs a deep check. |
| `crates/neo4j-vs-core/tests/equivalence_sweep.rs` | invariant 8 on 3,000 fixed seeds (deterministic, so coverage is too) |

To look at one failing equivalence seed, print `equivalence::case(seed)`'s request, `plan::compile(…).cypher()` and `equivalence::check`'s message.

## Adapter tests

| Test | What it holds |
|---|---|
| `crates/neo4j-vs-core/src/adapter.rs` (unit tests) | every request type, property merging and validation messages, `setProperties` without discovery when only `JOIN_PUSHDOWN` or `SCAN_UDF` change, the default scan UDF, malformed requests |
| `crates/neo4j-vs-core/tests/catalog_parity.rs` | offline: the catalog built from the fixture graph's schema rows equals the prototype's `NEO_RS` (18 tables: names, columns, types, adapter notes). The tables the prototype lacks (`N_ANY`, `R_ANY`, the list tables) are listed and pinned separately. `python -I tests/e2e/adapter_e2e.py --capture` rewrites `tests/fixtures/catalog_neo_rs.json`. |
| `crates/neo4j-vs-udf/src/adapter.rs` (unit tests) | discovery on a fake driver: the two procedures, rows of an unexpected shape, errors without the password or address |

## End-to-end suites

They run against the installed library (`make e2e`) and a Neo4j holding the e2e graphs.

**The graphs.**
- *Contents.* The 16-node fixture graph is `tests/e2e/graph/fixture.cypher`. The performance graph is generated, so it is the same every time: 200k `:Unit`, 600k `:FEEDS` and 500k `:Bulk`.
- *Loading.* `NEO4J_PASSWORD=… tests/e2e/load_graph.sh <container> all` loads both, in about 25 s.
- *Checking.* `load_graph.sh <container> fingerprint` prints a canonical description of the graph. `tests/e2e/graph/fingerprint.expected` holds the expected description.
- *CI.* `make e2e-graph` (`tests/e2e/neo4j_up.sh`) starts the container `neo4j-e2e` if needed. It loads the graphs into an empty database, and fails when the fingerprint differs, so a persistent runner loads only once.

**Reaching Neo4j from Exasol.**
- *Local runs* use the CONNECTION `NEO4J_E2E_CONNECTION`, by default `NEO4J_READER`.
- *CI* sets `NEO4J_E2E_ADDRESS` (the bolt address as Exasol sees it) and `NEO4J_E2E_PASSWORD`; the suites then create CONNECTION `NEO4J_E2E`.
- Helper tables go in the schema `NEO4J_E2E_WORK`.

| Target | Suite | What passes |
|---|---|---|
| `make e2e-diff` | `differential.py seeded` | the 580 captured prototype queries give the same multiset through `NEO4J_DIFF` (compiled to Cypher) as over snapshots of its tables (Exasol alone) |
| `make e2e-diff-random DIFF_QUERIES=2000 DIFF_SEED=…` | `differential.py random` | the same, for 15 fixed queries plus N generated ones. Half use the prototype's 13 query shapes. A quarter combine pattern tables with joins (outer joins on either side of a pattern, joins continuing from a pattern, a LEFT JOIN of a node table on a bound id, bushy joins). The last quarter use scalar functions, `CASE`, grouping on a function, `AVG` and list tables. It writes `differential-<seed>.json`. The generator is deterministic per seed; to replay a nightly failure, use the seed in the file name. |
| `make e2e-catalogue` | `catalogue.py [ID …]` | every catalogue case (`catalogue_cases.py`, 55 cases) meets its expectation: 51 equal to native Cypher through `NEO4J_SCAN`, 3 documented differences (C16, I11a, A11), 1 with no SQL form (A15). A case with `pushed=(…)` must also compile to one Cypher statement that contains each marker, e.g. `toLower(` for C03. |
| `make e2e-perf` | `perf.py smoke` | the performance targets, with 50 % headroom: selective query ≤ 0.12 s, `RETURN 1` floor ≤ 0.075 s, 8 concurrent selective queries ≤ 0.525 s wall, streaming ≥ 0.33 M rows/s (600k rows through the scan UDF) |
| `make e2e-perf-full PERF_TREND=…` | `perf.py full` | the smoke budgets, plus the 200k/600k query table, full pushdown against `JOIN_PUSHDOWN=OFF` (same rows); appends one JSON line to the trend file |
| `make e2e-bug001` | `bug001_probe.py` | the Exasol `UNION ALL` bug (BUG-001 in test names; user guide §6) still reproduces: the session that runs `COUNT(*)` over a UNION ALL with a virtual table is lost, and the database survives. When Exasol fixes it, the probe fails with the database version; set `EXPECT_FIXED = True` and it becomes a guard that the answer stays right. |

`make e2e-suites` runs `e2e-diff e2e-catalogue e2e-perf e2e-bug001` (CI's `exasol-e2e`, about 3 minutes). The nightly workflow's `differential-random` job runs 2,000 queries on a fresh seed and the full performance run. Both jobs need a self-hosted runner labelled `exasol-personal` with Exasol Personal and Docker, and run only when the repository variable `EXASOL_RUNNER` is `true`; they also read the variable `NEO4J_E2E_ADDRESS` and the secret `NEO4J_E2E_PASSWORD`.

**Avoiding BUG-001 in tests.** Do not write a global aggregate (no `GROUP BY`) over a `UNION ALL` that contains a virtual table. Aggregate each branch on its own, and combine the results: `SELECT (SELECT COUNT(*) FROM vs.T) + (SELECT COUNT(*) FROM local)`. A `GROUP BY` on a column is not affected.

## Table kinds

What the catalog builds, and the Cypher each table reads (`catalog::TableNotes`):

| Table | Cypher | Notes |
|---|---|---|
| `N_<LABEL>` | `(n:Label)` | one column per property |
| `N_ANY(NODE_ID, LABELS)` | `(n)` | every node, unlabelled ones too; `LABELS` is the label list as the scan writes a list (`["A", "B"]`) |
| `L_<LABEL>_<PROP>(NODE_ID, POS, ITEM)` | `(n:Label) WHERE n.prop IS NOT NULL UNWIND range(0, size(n.prop) - 1) AS i` | for a property whose every observed type is a list; `POS` counts from 1. An empty list has no rows. A LEFT JOIN to it falls back. |
| `R_<TYPE>` | `(s)-[r:TYPE]->(e)` | one column per property |
| `R_ANY(REL_ID, TYPE, START_ID, END_ID)` | `(s)-[r]->(e)` | every relationship |
| `U_<TYPE>` | `(s)-[r:TYPE]-(e)` | only for the types named in `UNDIRECTED_TABLES` (`'DEPENDS_ON,FEEDS'`). Each relationship appears in both directions, a self-loop once. The columns are `R_<TYPE>`'s, its overrides included. |
| pattern table (`PATTERNS`, `"match"`) | `MATCH <pattern>` or a `CALL { … RETURN DISTINCT … }` | A filter `HOPS <= k` (`<`, `=`, `>=`, `>`, `BETWEEN`, integer literals) on a column `length(p) ± c` bounds the pattern's single variable-length relationship (`*1..` becomes `*1..2`). The filter stays. |
| procedure table (`PATTERNS`, `"call"`) | `CALL { WITH <inputs> <call> RETURN … }` | `"call"` is a body that ends in `YIELD …` (or `WITH …`). `"inputs"` are node variables the body reads; joins bind them, and an unbound input is matched as any node. `"nodes"` and `"columns"` are as for patterns; `"distinct"` (default true) returns distinct rows. |

A procedure table, from `tests/e2e/graph/patterns.json`:

```json
"FEEDS_DIJKSTRA": {
  "call": "CALL apoc.algo.dijkstra(src, dst, 'FEEDS>', 'w') YIELD path, weight",
  "inputs": ["src", "dst"], "nodes": ["src", "dst"], "distinct": false,
  "columns": {"HOPS": {"expr": "length(path)", "type": "DECIMAL(9,0)"}, "COST": {"expr": "weight", "type": "DOUBLE"}}
}
```

`SELECT d.COST FROM N_UNIT a JOIN FEEDS_DIJKSTRA d ON d.SRC_ID = a.NODE_ID JOIN N_UNIT b ON d.DST_ID = b.NODE_ID WHERE a.UID = 1 AND b.UID = 2` runs the procedure once, for that pair. Variables the body declares are local to its `CALL { … }`.

**Grouping on a function** (`GROUP BY LOWER(NAME)`) takes two phases. Cypher groups on the raw key first, with partial aggregates, then on the normalised key (S1, S2), merging the partials. `AVG` is split into a sum and a count. A `DISTINCT` aggregate keeps a single phase.

## Scan tests

| Test | What it holds |
|---|---|
| `crates/neo4j-vs-bolt/tests/java_text.rs` | the text of 28,675 values (doubles, bytes, durations, points, temporals, maps) equals neo4j-java-driver 5.28.5's `Value.toString()` byte for byte. The corpus `tests/fixtures/java_text.tsv` comes from `tests/e2e/JavaText.java`: `java -cp neo4j-java-driver-all-5.28.5.jar tests/e2e/JavaText.java > crates/neo4j-vs-bolt/tests/fixtures/java_text.tsv`, on Java 19 or later (Maven Central has the jar). |
| `crates/neo4j-vs-bolt/tests/properties.rs` | a double's text reads back as the same double, with the fewest digits; DECIMAL cells round the shortest decimal half away from zero; DECIMAL parameters keep their value |
| `crates/neo4j-vs-udf/tests/scan_values.rs` | the snapshot test: what Exasol stored for 139 Cypher values × EMITS types through the prototype's Java UDF, its Rust UDF and `NEO4J_SCAN` (`tests/fixtures/scan_values.json`). The scan must equal Java except 8 listed deviations, each with its reason, and equal both prototypes wherever they agree. Regenerating it needs the reference prototype's `NEOX` scripts, which are not published: `make e2e`, then `python -I tests/e2e/capture_scan_values.py`. The fixture is part of the repository, so the test itself needs nothing. |
| `crates/neo4j-vs-udf/src/scan.rs` (unit tests) | `NEO4J_SCAN` on the SDK's `TestContext` with a fake driver: argument and parameter handling, every column type, errors without the password |

## Rules for every change

A change is done when:
- all gates are green;
- no coverage floor is lowered;
- golden diffs are reviewed;
- a new semantic rule comes with its row in the user guide's semantic contract (§4), a property test and a differential case;
- every bug fix comes with a regression test at the lowest layer that can express it, plus a corpus seed if a fuzzer could have found it.

**Panics.** Production code must not panic. `unwrap`, `expect`, `panic!` and indexing are denied outside tests.

**Secrets.** No error message may repeat a CONNECTION address or password: the scan replaces both in every driver message (`bolt::redact`). The user name is not replaced, since a short name would garble messages; the adapter's own messages never include it. Unit, property and fuzz tests assert this.

**Lint exceptions.** An exception is written next to the code, with its reason:
- the `unsafe_code` allowance on the macro-generated entry module;
- `clippy::unnecessary_wraps` on the SDK's fixed `RETURNS` signature;
- `clippy::too_many_lines` on table-driven tests ("one table of cases");
- `clippy::cast_precision_loss` and `cast_possible_truncation` in `convert::exact_double`, where the cast is checked to be exact.

## Building for another language container

1. Put the container's fingerprint in `rust-udf-fingerprint.txt`. It is embedded in the container's `exaudf/exaudfclient`, and the deploy-time error `Fingerprint mismatch: expected <fingerprint>, found …` names it too.
2. Set the matching `exasol-udf-sdk` and `exasol-udf-macros` versions in `Cargo.toml` (exact, `=`). If the container's rustc changed, set it in `rust-toolchain.toml`, `rust-version` and the Docker image as well.
3. Run `make build-so verify-so` for both architectures. `verify_so.sh` installs the matching `cargo-exasol-udf` for each SDK version.
4. Update the fingerprint in the operations guide (§1) and the README badge, and release ([releasing](releasing.md)).
