# Operations guide

This guide covers installing, connecting, securing and upgrading the Neo4j virtual schema. Writing queries is covered in [user-guide.md](user-guide.md), and the threat model in [security-review.md](security-review.md).

## 1. Compatibility

| Component | Supported |
|---|---|
| Exasol | with the Rust language container whose fingerprint equals `rust-udf-fingerprint.txt` (0.1.1: `0.36.0:rustc_1.100.1__20ddd0171_2026-11-25_`, the container `lc-rust-0.36.0` from [language-container-rs](https://github.com/exasol-labs/language-container-rs/releases)). Tested on Exasol 2026.2 (Exasol Personal), with that container installed next to the built-in 0.33.0 one (§6). |
| Architecture | linux-x86_64 and linux-aarch64: one `libneo4j_vs.so` per architecture |
| Neo4j | 5.26 LTS and 2026.x, Community or Enterprise, plain or TLS, single instance or cluster (`neo4j://` routing) |
| Neo4j 4.4 | Reads only, best effort. 4.4 honours neither the scan deadline nor cancellation (§4). |
| APOC / GDS | Only needed by the procedure tables that call them |

## 2. Installation

1. Upload `libneo4j_vs.so` for the database's architecture to a BucketFS directory, e.g. `/buckets/bfsdefault/default/neo4j-vs/`. Check it against `SHA256SUMS` first.
2. Run `sql/install.sql` with `${BUCKET_PATH}` replaced by that directory, and `${LANGUAGE}` by the `SCRIPT_LANGUAGES` alias of the matching Rust language container: usually `RUST`, another alias when it runs next to a second Rust container (§6). It creates the schema `NEO4J_VS` and three scripts:
   - `NEO4J_VS_VERSION`;
   - `NEO4J_SCAN`;
   - `NEO4J_ADAPTER`.

   Each script name must equal its entry point in the library.
3. Call `SELECT NEO4J_VS.NEO4J_VS_VERSION()`. It should return e.g. `neo4j-vs 0.1.0 (neo4rs 0.9.0-rc.12)`. If the library was built for another language container, this call fails with `Fingerprint mismatch: expected <fingerprint>, found <fingerprint>` (§6).
4. Create the CONNECTION (§3) and the virtual schema:

```sql
CREATE VIRTUAL SCHEMA NEO USING NEO4J_VS.NEO4J_ADAPTER WITH
    CONNECTION_NAME   = 'NEO4J'
    PATTERNS          = '{"DEPENDS_ON_REACH": {"match": "(src)-[:DEPENDS_ON*1..]->(dst)", "nodes": ["src", "dst"]}}'
    TYPE_OVERRIDES    = '{"N_ASSET.TAGS": "VARCHAR(20000) UTF8"}'
    UNDIRECTED_TABLES = 'DEPENDS_ON';
```

| Property | Meaning |
|---|---|
| `CONNECTION_NAME` | Required. The CONNECTION holding the Neo4j address, user and password. |
| `PATTERNS` | Pattern and procedure tables, as JSON (user guide §2). |
| `TYPE_OVERRIDES` | `{"TABLE.COLUMN": "<Exasol type>"}`, for columns whose type the sampling got wrong or that are too narrow. |
| `UNDIRECTED_TABLES` | A comma-separated list of relationship types. Each gets a `U_<TYPE>` table. |
| `JOIN_PUSHDOWN` | `OFF` is a diagnostic mode: only scans and filters are pushed. |
| `SCAN_UDF` | The scan to call, if not `NEO4J_SCAN` in the adapter's schema. |

An unknown property is refused, with the nearest valid name suggested. An invalid `PATTERNS` entry refuses the `CREATE`, `ALTER` or `REFRESH`, naming the pattern. Three checks run:
- **Structure:** names, node variables, columns and types. A pattern table may not take the name of a generated table (`N_…`, `R_…`, `L_…`, `U_…`); a label added to Neo4j later can cause that, and the `REFRESH` that finds it is refused (user guide §2).
- **Writes:** an updating clause (`CREATE`, `MERGE`, `SET`, `DELETE`, `REMOVE`, `FOREACH`, `LOAD CSV`, `IN TRANSACTIONS`) is refused. A word inside a string, a quoted name, a label or a property key doesn't count.
- **Neo4j:** each pattern table's query is sent to Neo4j as `EXPLAIN` through the CONNECTION. That catches syntax errors, unknown procedures and functions, and a procedure removed since the last refresh. Neo4j's message gives its position in the generated query, which renames the pattern's variables (`a` becomes `<table>_a`), so the column number can differ from the `PATTERNS` text.

A procedure that writes is not found by these checks. The scan's read transaction refuses it at query time ("Writing in read access mode not allowed"). A Neo4j label, type or property that cannot be mapped (e.g. a name with a backslash) is skipped, and the other tables are still built.

**Refresh.** The catalog is built at `CREATE` and rebuilt at `ALTER VIRTUAL SCHEMA NEO REFRESH`. Refresh after Neo4j gains labels, types or properties, and after a property's values change type (e.g. a few `criticality` values written as `'high'` where the rest are integers). After that refresh, the column is `VARCHAR` and marked as shown as text, so filters and aggregates on it run in Exasol like on any `VARCHAR` column: `SUM(CRITICALITY)` fails on `'high'` with Exasol's cast error, and `IS_NUMBER` guards it. Until the refresh the catalog still says `DECIMAL`: reading the column fails in `NEO4J_SCAN` when it meets a string, and a filter pushed to Neo4j (`CRITICALITY >= 4`) skips the strings without an error. Changing `PATTERNS`, `TYPE_OVERRIDES` or `UNDIRECTED_TABLES` with `ALTER VIRTUAL SCHEMA … SET` rebuilds the catalog too. `JOIN_PUSHDOWN` and `SCAN_UDF` take effect without a rebuild.

## 3. The CONNECTION

```sql
CREATE CONNECTION NEO4J
    TO 'neo4j+s://graph.example.com:7687?ca=/buckets/bfsdefault/default/neo4j-vs/ca.crt&timeout_ms=60000&max_rows=5000000'
    USER 'exasol_reader' IDENTIFIED BY '<password>';
```

The address is a Bolt URI with the schemes `bolt`, `bolt+s`, `bolt+ssc`, `neo4j` (routing), `neo4j+s` and `neo4j+ssc`. Options follow a `?`:

| Option | Default | Meaning |
|---|---|---|
| `ca` | none (system roots) | A BucketFS path of a PEM CA certificate, for a server certificate from a private CA. |
| `ssc` | `0` | `1` accepts any certificate. Use it for tests only, or use the `+ssc` schemes. |
| `timeout_ms` | `600000` | The deadline of one scan (§4). |
| `fetch` | `2000` | Records per Bolt PULL. |
| `max_rows` | no cap | The most rows one scan may return. A scan that would return more **fails**: it does not truncate (§4). |

An unknown or repeated option is refused. Error messages name the CONNECTION, never its address or credentials.

**Network.** The adapter and the scan run inside Exasol's UDF sandbox, so the database nodes, not your workstation, must reach the Neo4j Bolt port. With a local Exasol and a Neo4j in Docker, that means a bridge or a routable address, not `localhost`.

**The reader.** Give the CONNECTION a user that can only read:
- **Enterprise:** create a dedicated user with the built-in `reader` role, or a custom role with `MATCH` and `TRAVERSE` on just the graph and labels you publish.
- **Community:** has no roles, so every user can write. The scan still runs every statement in a **read transaction**, and Neo4j refuses writes in it. Tested on 5.26: `Neo.ClientError.Statement.AccessMode`.

Prefer Enterprise with a reader role, so the read-only guarantee does not rest on one layer.

**Who needs what in Exasol.** Analysts need only `SELECT` on the virtual schema. Exasol runs the pushdown with the rights of the schema's owner, and a user with `SELECT` alone can query and join the virtual tables (verified).

Do **not** grant analysts both of these:
- `EXECUTE` on `NEO4J_VS.NEO4J_SCAN`;
- `ACCESS` on the CONNECTION.

A user with both can run any read-only Cypher with the CONNECTION's credentials, bypassing the published tables. With either one alone, the call is refused. `CREATE` and `ALTER` of a virtual schema need the CONNECTION too. They are administrator rights, because `PATTERNS` is trusted Cypher.

## 4. Resource limits

| Limit | Where | Notes |
|---|---|---|
| Scan deadline | `timeout_ms` (default 10 minutes) | Exasol's `QUERY_TIMEOUT` cannot interrupt a UDF that is waiting for Neo4j, so every scan has its own deadline. At the deadline the scan closes its Bolt connection, and Neo4j 5.26 and 2026.x stop the query within about a second. neo4rs 0.9 cannot send a server-side transaction timeout with a read transaction. For a server-side limit as well, set `db.transaction.timeout` in `neo4j.conf`. Neo4j 4.4 ignores cancellation. |
| Row cap | `max_rows` | Protects Exasol from a runaway answer, e.g. a pattern table without a depth bound. The scan counts rows and fails at `max_rows + 1` with a message that names the option. A partial result is never returned. |
| Neo4j memory | `db.memory.transaction.max` in `neo4j.conf` | Neo4j's own guard against one query using too much memory. |
| Connections | one Bolt connection per scan | Exasol runs one scan per pushed query. Parallel queries open parallel connections. Size Neo4j's `server.bolt.thread_pool_max_size` accordingly. |

## 5. Procedure tables and APOC

A procedure table calls whatever its `call` body names, for example `apoc.algo.dijkstra` or a `gds.*` stream procedure. The plugin must be installed on the Neo4j server, and the reader needs `EXECUTE PROCEDURE` on it (Enterprise). Neo4j's Docker image installs APOC with `NEO4J_PLUGINS='["apoc"]'`. A missing procedure fails the query with Neo4j's error, which names the procedure.

## 6. Upgrades

**The library.** The language container accepts only a library built against its exact Rust UDF SDK and rustc. The pair the build used is in `rust-udf-fingerprint.txt`. To upgrade:
1. Before an Exasol upgrade that changes the Rust language container, check that a release exists for the new fingerprint.
2. Replace `libneo4j_vs.so` in BucketFS. BucketFS needs a few seconds to sync.
3. Call `NEO4J_VS_VERSION()`. A fingerprint mismatch fails here, before any virtual schema is affected.
4. Run `ALTER VIRTUAL SCHEMA … REFRESH` on each virtual schema, so its catalog is rebuilt by the new adapter.

To roll back, put the previous library back and refresh again.

**A second Rust language container.** Every library in a Rust container must be built for its exact fingerprint, and one alias serves one container. When other Rust libraries on the database still need the current container (Exasol Personal 2.5.0, for example, ships 0.33.0), install the container this library needs next to it, under its own alias, instead of replacing `RUST`:
1. Put [`lc-rust-0.36.0-<arch>.tar.gz`](https://github.com/exasol-labs/language-container-rs/releases), extracted, in a BucketFS directory, e.g. `/buckets/bfsdefault/default/rust036/`. On a local Exasol Personal there is no BucketFS upload: extract it into the deployment's file-mapped bucket (`<deployment>/local/runtime/exa/bucketfs/bfsdefault/default/rust036/`), as the container's installation guide describes.
2. Append an alias to the current value, keeping every entry:
   ```sql
   SELECT SYSTEM_VALUE FROM EXA_PARAMETERS WHERE PARAMETER_NAME = 'SCRIPT_LANGUAGES';
   ALTER SYSTEM SET SCRIPT_LANGUAGES = '<that value> RUST036=localzmq+protobuf:///bfsdefault/default/rust036?lang=rust#buckets/bfsdefault/default/rust036/exaudf/exaudfclient';
   ```
3. Run `sql/install.sql` with `${LANGUAGE}` = `RUST036`, and call `NEO4J_VS_VERSION()`.

When the database's own container reaches the library's fingerprint, reinstall with `${LANGUAGE}` = `RUST` and remove the alias.

**Neo4j.** A minor upgrade within 5.26 or 2026.x needs no action. After a schema change (new labels, types or properties), refresh. Before moving to a Neo4j major version, run the repository's end-to-end suites (`make e2e-suites`, development guide) against it.

## 7. The Exasol `UNION ALL` bug

`COUNT(*)` (or `SUM`, `MIN`, `MAX`) over a `UNION ALL` that contains a virtual table aborts the session. This is an Exasol core bug in the compiler's `PushGroupByIntoUnions`. Any virtual schema that advertises pushable aggregates triggers it. The database survives, the session does not. The workaround, an aggregate per branch, is in the user guide (§6).

The repository's `python -I tests/e2e/bug001_probe.py` reproduces the bug and checks the workaround:
- While the bug is present, the probe passes.
- Once an Exasol version fixes it, the probe fails and names that version. Set `EXPECT_FIXED = True`, and the probe becomes a guard that the answer stays right.

Run it after every Exasol upgrade. Tell agents and analysts about the workaround: Semantic Views models are not affected, because they aggregate per fact branch.

## 8. Diagnostics

| Symptom | Look at |
|---|---|
| A slow query | `EXPLAIN VIRTUAL <query>` shows the Cypher sent and the fallback rung. |
| A wrong-looking answer | Re-run with `ALTER VIRTUAL SCHEMA … SET JOIN_PUSHDOWN = 'OFF'`: Exasol then does all relational work. A different answer is an adapter bug: report it with both plans. |
| `Fingerprint mismatch: expected …, found …` | The library does not match the language container (§6). The message names the fingerprint the container expects. |
| `F-UDF-CL-RUST-9001: UDF error: NEO4J_…` (any other) | An ordinary adapter or scan error. `F-UDF-CL-RUST-9001` is the language container's generic prefix for every error a Rust UDF raises, a fingerprint mismatch included: read the text after it. Text starting with `NEO4J_ADAPTER` comes from the adapter (`CREATE`/`REFRESH`, planning); text starting with `NEO4J_SCAN` from the scan (query time); the rows below match it. |
| `NEO4J_SCAN cannot read CONNECTION …` | The CONNECTION does not exist, or the calling user may not access it (§3). |
| `… more than N rows …` | `max_rows` was reached (§4). |
| `the scan did not finish within N ms` | `timeout_ms` was reached (§4). |
