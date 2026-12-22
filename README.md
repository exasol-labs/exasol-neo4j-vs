<div align="center">

<img src="docs/assets/logo.svg" alt="A graph of connected nodes becoming a table" width="360">

# Neo4j Virtual Schema for Exasol

**Query your Neo4j graph with plain SQL, live, from Exasol, and join it with everything else you have.**

[![Version](https://img.shields.io/badge/version-0.1.1-blue)](CHANGELOG.md)
[![License: MIT](https://img.shields.io/badge/license-MIT-green)](LICENSE)
[![Rust](https://img.shields.io/badge/rust-1.100.1-orange?logo=rust)](rust-toolchain.toml)
[![Exasol Rust SLC](https://img.shields.io/badge/Exasol%20Rust%20SLC-0.36.0-00a59a)](rust-udf-fingerprint.txt)
[![Neo4j](https://img.shields.io/badge/Neo4j-5.26%20LTS%20%7C%202026.x-018bff?logo=neo4j&logoColor=white)](#quick-start)
[![Coverage](https://img.shields.io/badge/coverage-100%25-brightgreen)](docs/coverage-exclusions.md)

[Quick start](#quick-start) ·
[User guide](docs/user-guide.md) ·
[Operations](docs/operations.md) ·
[Development](docs/development.md) ·
[Changelog](CHANGELOG.md)

</div>

---

```sql
SELECT a.UID, COUNT(*) AS OUT_DEGREE
FROM   NEO.N_UNIT a
JOIN   NEO.R_FEEDS r ON r.START_ID = a.NODE_ID
GROUP  BY a.UID
ORDER  BY OUT_DEGREE DESC
LIMIT  5;
```

That query does not copy 600,000 relationships into Exasol. The adapter turns the whole thing (join, grouping, ordering and limit) into one Cypher statement. Neo4j runs it, and five rows come back:

```cypher
MATCH (a_n:`Unit`)
MATCH (a_n)-[r_r:`FEEDS`]->(r_e)
WITH a_n.`uid` AS g0, count(*) AS a0
WITH g0 AS c0, a0 AS c1, a0 AS o0, g0 AS o1
RETURN c0, c1 ORDER BY o0 IS NULL DESC, o0 DESC, o1 IS NULL ASC, o1 ASC LIMIT 5
```

---

## Why this exists

Graphs answer questions that tables struggle with: *what breaks if this pump fails*, *which suppliers sit three hops from a sanctioned entity*, *which assets count as critical once the ontology is taken into account*. Your **numbers** live somewhere else: costs, orders, telemetry, the warehouse that every dashboard, BI tool, notebook and AI agent already speaks to.

The usual bridge is a nightly export of the graph into the warehouse. It is stale by morning, it flattens the graph into whatever tables someone guessed you would need, and every new question means a new pipeline.

This adapter makes Neo4j a **live part of your Exasol database**:

- **No copies, no pipelines.** Every query reads the graph as it is right now.
- **One language.** Analysts, BI tools and agents write the SQL they already know. Nobody has to learn Cypher to ask a graph question.
- **Graph power where it matters.** Paths, reachability, shortest paths, ontology closure and graph algorithms are published as ordinary tables, so they join, filter and aggregate like any other.
- **The graph next to your facts.** Join a graph-derived dimension to a billion-row fact table, or put it into a governed semantic model.

## What you get

When you create the virtual schema, the adapter reads Neo4j's schema and gives you tables:

| Table | What it is |
|---|---|
| `N_ASSET`, `N_UNIT`, … | one table per node label, one column per property, plus `NODE_ID` |
| `R_FEEDS`, `R_DEPENDS_ON`, … | one table per relationship type, with `START_ID`, `END_ID` and the properties |
| `U_DEPENDS_ON` | the same relationships read in both directions, for undirected questions |
| `L_ASSET_TAGS` | a list property, one row per element, ready to join and filter |
| `N_ANY`, `R_ANY` | every node with its labels, every relationship with its type: for exploring a graph you don't know yet |
| **pattern tables** | any Cypher pattern you publish, as a table |
| **procedure tables** | APOC or GDS procedures, as a table |

Joining nodes to relationships is graph traversal. The adapter recognises it as such and sends Neo4j a `MATCH` pattern, not a stack of joins.

## Graph-native power, in SQL

Some questions have no join form, for example "at any depth" or "the shortest route". For these, an administrator publishes a **pattern table**: a name, a Cypher pattern and the columns it exposes. Analysts then use it like any other table.

```sql
ALTER VIRTUAL SCHEMA NEO SET PATTERNS = '{
  "DEPENDS_ON_REACH": {"match": "(src)-[:DEPENDS_ON*1..]->(dst)", "nodes": ["src", "dst"]},
  "EFFECTIVE_TYPE":   {"match": "(asset:Asset)-[:HAS_TYPE]->(:Class)-[:SUBCLASS_OF*0..]->(class:Class)",
                       "nodes": ["asset", "class"]},
  "DEPENDS_ON_SHORTEST": {"match": "p = shortestPath((src:Asset)-[:DEPENDS_ON*1..]->(dst:Asset))",
                          "where": "src <> dst", "nodes": ["src", "dst"], "distinct": false,
                          "columns": {"HOPS": {"expr": "length(p)", "type": "DECIMAL(9,0)"}}},
  "FEEDS_DIJKSTRA":   {"call": "CALL apoc.algo.dijkstra(src, dst, ''FEEDS>'', ''w'') YIELD path, weight",
                       "inputs": ["src", "dst"], "nodes": ["src", "dst"], "distinct": false,
                       "columns": {"COST": {"expr": "weight", "type": "DOUBLE"}}}
}';
```

**Everything asset 42 depends on, at any depth:**

```sql
SELECT b.NAME
FROM   NEO.N_ASSET a
JOIN   NEO.DEPENDS_ON_REACH r ON r.SRC_ID = a.NODE_ID
JOIN   NEO.N_ASSET b          ON r.DST_ID = b.NODE_ID
WHERE  a.KEY = 42;
```

**An ontology roll-up: assets per class, subclasses included:**

```sql
SELECT k.IRI, COUNT(*) AS ASSETS
FROM   NEO.N_ASSET a
JOIN   NEO.EFFECTIVE_TYPE t ON t.ASSET_ID = a.NODE_ID
JOIN   NEO.N_CLASS k        ON k.NODE_ID  = t.CLASS_ID
GROUP  BY k.IRI;
```

This query runs as a single Cypher statement in 0.17 s, with the pattern placed inside a `CALL { … }` subquery and the grouping done in Neo4j.

**A weighted shortest path, with an APOC algorithm:**

```sql
SELECT b.UID, d.COST
FROM   NEO.N_UNIT a
JOIN   NEO.FEEDS_DIJKSTRA d ON d.SRC_ID = a.NODE_ID
JOIN   NEO.N_UNIT b         ON d.DST_ID = b.NODE_ID
WHERE  a.UID = 12345 AND b.UID IN (12346, 99999);
```

Your joins bind the procedure's inputs, so Dijkstra runs once per pair you asked about, not over the whole graph.

**Depth limits are pushed too.** Write `WHERE HOPS <= 3` on a path table, and Neo4j receives `*1..3`. It never enumerates every path only for Exasol to throw most of them away.

### Then let SQL do what SQL is good at

Top-k per group, CTE pipelines, `ROLLUP`, window functions and joins with warehouse data are awkward in Cypher and natural in SQL. Exasol runs them on top of the pushed result:

```sql
SELECT PLANT, UID, W
FROM (SELECT a.PLANT, a.UID, SUM(r.W) AS W
      FROM NEO.N_UNIT a JOIN NEO.R_FEEDS r ON r.START_ID = a.NODE_ID
      WHERE a.PLANT IN ('P0', 'P1')
      GROUP BY a.PLANT, a.UID)
QUALIFY ROW_NUMBER() OVER (PARTITION BY PLANT ORDER BY W DESC, UID) <= 2;
```

### The graph in your semantic layer

Put the graph into an [Exasol Semantic Views](https://github.com/exasol-labs/exasol-semantic-views) model as a live dimension. [`examples/esv/`](examples/esv/) joins local maintenance work orders to asset attributes computed in Neo4j and publishes a governed metric:

```sql
SELECT dependency_count, total_cost_eur, work_orders
FROM   SEM_NEO4J_DEMO.MAINTENANCE
GROUP  BY dependency_count;
```

```
DEPENDENCY_COUNT | TOTAL_COST_EUR | WORK_ORDERS
               0 |          75.00 |           1
               1 |        3250.25 |           4
               2 |        2740.50 |           4
```

The cost comes from the warehouse and the dependency count from the graph, read at query time.

## How it works

```
  SQL ──► Exasol ──pushdown request──► NEO4J_ADAPTER (Rust)
                                         │  compiles joins, filters, aggregates,
                                         │  ordering and limits into one Cypher statement
                                         ▼
          Exasol ◄──rows── NEO4J_SCAN (Rust UDF) ──Bolt, read transaction──► Neo4j
```

- **One library, three entry points.** `libneo4j_vs.so` holds the adapter, the scan UDF and a version check. It is written in Rust on the [neo4rs](https://github.com/neo4j-labs/neo4rs) driver and runs in Exasol's Rust language container.
- **It never fails a valid query.** If a query can't become one Cypher statement, the adapter steps down a fallback ladder: **cypher**, then **split** (one statement per connected part), then **tables** (filtered scans joined in Exasol), then **empty** (a provably empty result). The answer is the same on every rung; only the cost differs. `EXPLAIN VIRTUAL` shows which rung was used and the Cypher that was sent.
- **Literals are always parameters.** Your values travel as Bolt parameters, never as Cypher text.

## Correct, not just convenient

Cypher and SQL disagree in places such as empty strings, NaN, `SUM` over nothing, NULL ordering, `IN` lists with NULLs and relationship reuse. The adapter has a written **semantic contract** of 13 rules, and always gives the answer Exasol would give for the same data in a local table. The rules and the traps behind them are in the [user guide](docs/user-guide.md#4-the-semantic-contract).

That claim is tested, not assumed:

| Check | Result |
|---|---|
| Differential testing: each SQL query runs through the adapter and against a local copy of the same data in Exasol | identical answers for all 580 fixed queries and all 2,015 of a 2,000-query random run (plus 15 fixed) |
| The expressiveness catalogue: 55 common and advanced Cypher idioms, each written in SQL and compared with native Cypher | all 55 as expected |
| Coverage of the Rust code | 100 % of lines, functions and regions, enforced so it can never fall |
| Fuzzing of the request parser, the compiler, identifier escaping and the connection options | 9 targets |
| Property tests | up to 100,000 cases each |

## Fast

- **Startup in milliseconds.** The Rust scan starts in about 0.05 s, compared with about 1.45 s for a Java UDF that loads a driver jar. Most graph questions are small, so the floor is what you feel.
- **Neo4j does the graph work.** A fully pushed query costs about 0.1 s plus Neo4j's own time, and only the answer crosses the wire.
- **Honest about the expensive cases.** Joins with local Exasol tables aren't pushed by Exasol, so they scan the graph. The user guide shows the cheap alternative: an `IN` list, 0.11 s instead of 1.35 s.

## Safe by default

- **Read-only.** Every scan runs in a read transaction, and Neo4j refuses writes, even from hand-written Cypher.
- **Least privilege.** Analysts need only `SELECT` on the virtual schema. Credentials stay in an Exasol CONNECTION and never appear in SQL, plans or error messages.
- **Bounded.** Each scan has a deadline (`timeout_ms`), and an optional row cap (`max_rows`) fails a runaway query instead of flooding Exasol.
- **Governed.** Only administrators publish pattern tables, so analysts get graph power without raw Cypher.

The full threat model and the tests behind it are in the [security review](docs/security-review.md).

## Quick start

1. Unpack the release package `neo4j-vs-<version>.tar.gz`, check it with `shasum -a 256 -c SHA256SUMS`, and upload the library for your database's architecture (`linux-x86_64/` or `linux-aarch64/`) to BucketFS, e.g. `/buckets/bfsdefault/default/neo4j-vs/`.
2. Run [`sql/install.sql`](sql/install.sql) with `${BUCKET_PATH}` set to that directory and `${LANGUAGE}` to the alias of the Rust language container 0.36.0 (usually `RUST`; see [operations guide §6](docs/operations.md#6-upgrades) for running it next to an older container), then check:
   ```sql
   SELECT NEO4J_VS.NEO4J_VS_VERSION();   -- neo4j-vs 0.1.0 (neo4rs 0.9.0-rc.12)
   ```
3. Connect and create the schema:
   ```sql
   CREATE CONNECTION NEO4J TO 'neo4j+s://graph.example.com:7687?timeout_ms=60000'
       USER 'exasol_reader' IDENTIFIED BY '<password>';

   CREATE VIRTUAL SCHEMA NEO USING NEO4J_VS.NEO4J_ADAPTER WITH CONNECTION_NAME = 'NEO4J';

   SELECT * FROM NEO.N_ANY LIMIT 10;   -- say hello to your graph
   ```

Supported: Neo4j 5.26 LTS and 2026.x (Community or Enterprise, TLS, clusters through `neo4j://`), on Exasol with the Rust language container named in [`rust-udf-fingerprint.txt`](rust-udf-fingerprint.txt).

## Documentation

| | |
|---|---|
| [User guide](docs/user-guide.md) | tables, pattern tables, what is pushed, the semantic contract and its traps, element IDs, a known Exasol bug, Semantic Views, `CONNECT BY` |
| [Operations guide](docs/operations.md) | installation, properties, connection options, the reader role, TLS, limits, upgrades, diagnostics |
| [Security review](docs/security-review.md) | injection, secrets, read-only access, resource limits, with the probes that back each claim |
| [Development guide](docs/development.md) | the crates, the toolchains, the quality gates, the test suites |
| [Releasing](docs/releasing.md) | building, verifying and packaging a release |
| [Changelog](CHANGELOG.md) | what changed |

## Limits worth knowing

- **Results are rows, not subgraphs.** Paths come back as values such as hop counts and rendered paths, not as graph structures. Graph UIs remain the place to look at subgraphs.
- **Some joins aren't pushed.** Exasol doesn't push joins with local tables, `EXISTS` or `IN (subquery)` into virtual schemas.
- **`CONNECT BY` isn't pushed.** Exasol runs hierarchical queries itself over the whole relationship type. Use pattern tables or the `REACH` script on large graphs ([user guide §8](docs/user-guide.md#8-hierarchical-queries-connect-by)).
- **A known Exasol core bug.** `COUNT(*)` over a `UNION ALL` that contains a virtual table loses the session. There is a simple workaround ([user guide §6](docs/user-guide.md#6-an-exasol-bug-aggregates-over-union-all)), and a probe tells you when it is fixed.
- **Neo4j 4.4 is best effort.** It is supported for reads, but its queries cannot be cancelled at the deadline.

## Building

```bash
make quality                 # fmt, clippy, docs, tests, coverage ratchet, cargo-deny, fuzz replay
make release                 # both architectures, verified, packaged with SHA256SUMS
```

Details are in the [development guide](docs/development.md).

## License

MIT. See [LICENSE](LICENSE).
