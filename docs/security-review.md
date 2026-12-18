# Security review

Scope: `libneo4j_vs.so` 0.1.0 (adapter, scan, version), `sql/install.sql`, and how they are deployed. Reviewed on 17 December 2026 against Exasol 2026.2 and Neo4j 5.26.35 Community. Every claim below marked *verified* was run on that setup. The probes are listed in §7.

## 1. Trust boundaries

| Party | Trusted with | Can change |
|---|---|---|
| Exasol administrator (owner of `NEO4J_VS` and the virtual schema) | the CONNECTION's credentials, the Cypher in `PATTERNS` | the virtual schema's properties, the CONNECTION, the scripts |
| Analyst (SELECT on the virtual schema) | the published tables | nothing but the SQL they write |
| Neo4j | the data | the schema the adapter discovers: label, type and property names |

The analyst's SQL and the names discovered in Neo4j are **untrusted**. `PATTERNS` and the scan's Cypher argument are **trusted**: only the administrator sets them.

## 2. Injection

| Path | Defence | Tests |
|---|---|---|
| Analyst SQL literals into Cypher | Never concatenated. Every literal becomes a query parameter (`$p1`, …), passed through Bolt as a value. | unit, golden, property, differential |
| Neo4j names (labels, types, properties) into Cypher | Always backtick-quoted, with inner backticks doubled (`escape_identifier`). Names containing `\` are refused and not mapped, because Neo4j expands `\uXXXX` before tokenising, even inside backticks (S12). | unit, property, fuzz (`identifier_escape`), live test against Neo4j (`neo4j_live.rs`) |
| Neo4j names into Exasol identifiers | Reduced to `[A-Z0-9_]` (`sql_name`). | unit, property |
| Cypher and values into the pushdown SQL | SQL string literals with `'` doubled (`sql_string`), identifiers with `"` doubled (`sql_ident`). The EMITS types are rendered from parsed types: `TYPE_OVERRIDES` text is parsed by `DataType::parse` and re-rendered, never copied. | unit, fuzz (`compile`, `adapter_call`) |
| The pushdown request JSON | A strict typed model. Unknown or ill-formed requests fall back or are refused, and never panic. | fuzz (`pushdown_parse`, `adapter_call`), properties at 100k cases |
| CONNECTION address options | Strict parser: unknown or repeated options are refused. Errors never repeat the address. | unit, property (`never_panics_and_never_leaks`), fuzz (`connection_options`) |
| `PATTERNS` Cypher | **Inserted as written.** This is by design: it is the administrator's Cypher. The adapter checks only its structure (table names, `call` ends in `YIELD`, declared columns). | — |

**Residual risk.** Anyone who can `ALTER` the virtual schema can run any Cypher that the CONNECTION's Neo4j user may run, through `PATTERNS`. Treat `ALTER` on the virtual schema like holding the CONNECTION itself.

## 3. Read-only access

Writes are blocked at three layers:

1. **The scan always uses a read transaction** (`execute_read`). On Neo4j 5.26 Community, a write through `NEO4J_SCAN` was refused with `Neo.ClientError.Statement.AccessMode: Writing in read access mode not allowed`, and the graph was unchanged (*verified*). This holds for `PATTERNS` Cypher too.
2. **The Neo4j user.** On Enterprise, use a user with the `reader` role or a narrower role (operations guide §3). Community has no roles, so layer 1 is the only guard there.
3. **Exasol privileges.**
   - A user with only `SELECT` on the virtual schema can query and join it, but cannot call the scan directly: "insufficient privileges for calling script" (*verified*).
   - `EXECUTE` on the scan without `ACCESS` on the CONNECTION is refused too: "NEO4J_SCAN cannot read CONNECTION …" (*verified*).
   - Only a user holding **both** can run arbitrary read-only Cypher (*verified*).

   Analysts therefore need neither: Exasol runs the pushdown with the owner's rights. `sql/install.sql` warns against granting both.

## 4. Secrets

- The password comes only from the CONNECTION. The adapter and the scan read it at run time, and it is never written to the catalog, the pushdown SQL or `EXPLAIN VIRTUAL`, which carry only the CONNECTION's **name**.
- Every error passes through `redact()`, which removes the password and the address. Tests cover Neo4j errors that echo both.
- Nothing logs. The library has no `println!` or logging calls, and errors are the only output.
- TLS: `+s` schemes verify against the system roots or the `ca` certificate. `ssc=1` and `+ssc` turn verification off, and the operations guide marks them as test-only.

## 5. Resource limits

| Risk | Control | Status |
|---|---|---|
| A query that runs for hours (e.g. an unbounded variable-length pattern) | `timeout_ms`, enforced by the scan: at the deadline the scan drops the Bolt connection, and Neo4j 5.26 and 2026.x end the query within about a second. | in place. The timeout is not also sent as a server transaction timeout: neo4rs 0.9 cannot do that in a read transaction. The operations guide recommends `db.transaction.timeout` on the server. |
| A result too large for Exasol | the CONNECTION option `max_rows`. The scan counts rows and fails at `max_rows + 1` with an error that names the option. It never truncates silently. | in place, with unit and property tests |
| Exasol's `QUERY_TIMEOUT` cannot stop a UDF waiting on Neo4j | covered by `timeout_ms` | documented |
| Memory in Neo4j | `db.memory.transaction.max` on the server | documented |
| Neo4j 4.4 ignores cancellation | 4.4 is supported for reads only, best effort | documented |
| A panic in the library | clippy denies `panic!` and indexing that may panic. The release profile keeps `panic = "unwind"`, so the SDK's shims report a panic as a UDF error instead of killing `exaudfclient`. | fuzzing (9 targets), `#![forbid(unsafe_code)]` outside the SDK shims |

## 6. Supply chain

- `cargo-deny` checks advisories, licences, bans and sources in every `make quality`. The one ignored advisory, RUSTSEC-2026-0543, is chrono's "unmaintained" notice, not a vulnerability. Both exasol-udf-sdk and neo4rs require chrono. Re-check it on every bump.
- `Cargo.lock` is part of the source, and release builds use `--locked`.
- The release ships `SHA256SUMS` for both libraries. Verify them before uploading to BucketFS.

## 7. Probes run for this review

| Probe | Result |
|---|---|
| `cypher-shell --access-mode read "CREATE (n:P7Probe) DELETE n"` | refused, AccessMode |
| `NEO4J_SCAN('NEO4J_READER', 'CREATE (n:P7Probe) DELETE n RETURN 1')` | refused, AccessMode; `MATCH (n:P7Probe)` returns 0 |
| A temporary Exasol user with no grants: SELECT from the virtual schema | refused |
| … with SELECT on the virtual schema: a scan and a join | answered |
| … calling `NEO4J_SCAN` directly | refused (script privilege) |
| … with EXECUTE on the scan | refused (CONNECTION access) |
| … with EXECUTE and ACCESS on the CONNECTION | answered: this is why the two must not be granted together |

The temporary user was dropped afterwards.

## 8. Open items

- Neo4j Enterprise was not available for this review, so role-based restrictions (layer 2) are documented, not tested.
- A server-side transaction timeout needs a driver that supports it in read mode, either neo4rs after 0.9 or the `neo4j` crate behind the `Driver` trait. Re-check on the next driver bump.
