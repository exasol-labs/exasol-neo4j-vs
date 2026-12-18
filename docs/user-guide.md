# User guide

The Neo4j virtual schema makes a Neo4j graph look like a set of Exasol tables. You query it with ordinary Exasol SQL. The adapter translates each query, joins included, into one Cypher statement where it can. Neo4j runs that statement and only the answer travels back.

This guide is for people who write SQL against the virtual schema. Installation, connections and upgrades are in [operations.md](operations.md).

## 1. Tables

When the virtual schema is created or refreshed, the adapter reads Neo4j's schema and builds these tables:

| Table | Rows | Columns |
|---|---|---|
| `N_<LABEL>` | every node with that label | `NODE_ID`, then one column per property |
| `R_<TYPE>` | every relationship of that type | `REL_ID`, `START_ID`, `END_ID`, then one column per property |
| `U_<TYPE>` | each relationship of that type in **both** directions (a self-loop once). Only built for the types named in `UNDIRECTED_TABLES`. | as `R_<TYPE>` |
| `L_<LABEL>_<PROPERTY>` | one row per element of a list property | `NODE_ID`, `POS` (from 1), `ITEM` |
| `N_ANY` | every node, unlabelled ones too | `NODE_ID`, `LABELS` (e.g. `["Asset", "Pump"]`) |
| `R_ANY` | every relationship | `REL_ID`, `TYPE`, `START_ID`, `END_ID` |
| pattern and procedure tables | defined by an administrator in `PATTERNS` (§2) | `<VAR>_ID` for each node variable, then the declared columns |

Names are upper case. Any character other than `A–Z`, `0–9` and `_` becomes `_`. Neo4j names that contain a backslash are not mapped (§4, S12).

**Types.** Property types come from Neo4j's schema procedures, which **sample** the data:

| Neo4j | Exasol |
|---|---|
| Integer | `DECIMAL(19,0)` |
| Float | `DOUBLE` |
| Boolean | `BOOLEAN` |
| Date | `DATE` |
| LocalDateTime | `TIMESTAMP` |
| String, lists, other types, or mixed types | `VARCHAR(2000) UTF8`, as text |

**Column names.** A property's column is its name in upper case, with every character other than a letter, a digit or `_` replaced by `_`. A name that does not start with a letter, or that is an Exasol reserved word (`date`, `order`, `level`, `start`, `end`, `year`, …), gets `P_` in front: `date` becomes `P_DATE`, so every column works without quotes. When two properties map to the same name, the later one gets `_2`, `_3`, and so on.

**Comments.** Every table and column carries a comment that says what it is in Neo4j. Read them in your SQL client's schema browser or in the dictionary:

```sql
SELECT COLUMN_TABLE, COLUMN_NAME, COLUMN_COMMENT
FROM EXA_ALL_COLUMNS WHERE COLUMN_SCHEMA = 'NEO' ORDER BY COLUMN_TABLE, COLUMN_ORDINAL_POSITION;
```

A property column's comment gives the Neo4j property name and the types Neo4j reported, why the column was renamed, whether its values are shown as text (see above), and the list table of a list property. A pattern table's comment quotes its Cypher; an expression column's quotes its expression. The adapter writes the comments at every `CREATE` and `REFRESH`. `COMMENT ON` a virtual table or column is refused by Exasol; `COMMENT ON SCHEMA` works and survives a refresh.

If the sample was wrong or a text column is too short, an administrator can override the type with `TYPE_OVERRIDES` (for example `'{"N_ASSET.TAGS": "VARCHAR(20000) UTF8"}'`).

**Text that is not a Neo4j string.** A list, a property of mixed types (an integer on some nodes, a string on others) or another non-string type is shown as its text: `["sil3", "atex"]`, `170765`. Neo4j cannot compare that text, so the adapter pushes such a column only as a plain column in the select list. Exasol evaluates everything else on the text: filters (`TAGS LIKE '%sil3%'`, `SERIAL = '170765'`), functions, `GROUP BY`, `ORDER BY` and aggregates (`MAX(SERIAL)`). The answers are those of the text, as in a local table. Only the work moves to Exasol, after a scan of the column. A `TYPE_OVERRIDES` entry that turns a typed property into `VARCHAR` gets the same treatment. For list membership on large graphs, join the list table `L_<LABEL>_<PROPERTY>` instead: its `ITEM` holds the elements themselves, and filters on it are pushed when the elements have one type.

Join nodes and relationships on their IDs:

```sql
SELECT a.NAME, b.NAME
FROM NEO.N_ASSET a
JOIN NEO.R_DEPENDS_ON d ON d.START_ID = a.NODE_ID
JOIN NEO.N_ASSET b      ON d.END_ID  = b.NODE_ID
WHERE a.KEY = 7;
```

That whole query runs as one `MATCH (a:Asset)-[d:DEPENDS_ON]->(b:Asset) WHERE …` in Neo4j. To see what was sent, use `EXPLAIN VIRTUAL SELECT …`.

## 2. Pattern tables and procedure tables

Some Cypher has no join form, such as variable-length paths, shortest paths, ontology closure and graph algorithms. An administrator publishes these as named tables in the `PATTERNS` property, a JSON object. Analysts then query and join them like any other table.

```json
{
  "DEPENDS_ON_REACH": {"match": "(src)-[:DEPENDS_ON*1..]->(dst)", "nodes": ["src", "dst"]},
  "EFFECTIVE_TYPE":   {"match": "(asset:Asset)-[:HAS_TYPE]->(:Class)-[:SUBCLASS_OF*0..]->(class:Class)",
                       "nodes": ["asset", "class"]},
  "DEPENDS_ON_PATHS": {"match": "p = (src)-[:DEPENDS_ON*1..]->(dst)", "nodes": ["src", "dst"], "distinct": false,
                       "columns": {"HOPS": {"expr": "length(p)", "type": "DECIMAL(9,0)"}}},
  "DEPENDS_ON_SHORTEST": {"match": "p = shortestPath((src:Asset)-[:DEPENDS_ON*1..]->(dst:Asset))",
                          "where": "src <> dst", "nodes": ["src", "dst"], "distinct": false,
                          "columns": {"HOPS": {"expr": "length(p)", "type": "DECIMAL(9,0)"}}}
}
```

A pattern table's name is an upper-case SQL identifier, the key of its entry. It must not be the name of a table the adapter generates from Neo4j's schema (`N_ASSET`, `R_DEPENDS_ON`, `L_ASSET_TAGS`, `U_DEPENDS_ON`, `N_ANY`, `R_ANY`): such an entry refuses the `CREATE`, `ALTER` or `REFRESH`, naming the table it collides with. A label or type added to Neo4j later can create the collision, and the next `REFRESH` is then refused until the pattern is renamed. A name that does not start with `N_`, `R_`, `L_` or `U_` never collides.

| Key | Meaning |
|---|---|
| `match` | The Cypher pattern. |
| `where` | An optional condition on the pattern. Use it to state path semantics, e.g. `src <> dst`. |
| `nodes` | Node variables. Each becomes a column `<VAR>_ID`, which you join to `N_<LABEL>.NODE_ID`. |
| `columns` | Typed expression columns: `{"expr": "<cypher>", "type": "<Exasol type>"}`. |
| `distinct` | `true` (the default) returns distinct node tuples, i.e. "is reachable". `false` returns one row per match, i.e. one per path. |
| `call`, `inputs` | A **procedure table**. `call` replaces `match` and holds a body that ends in `YIELD …`, e.g. `CALL apoc.algo.dijkstra(src, dst, 'FEEDS>', 'w') YIELD path, weight`. `inputs` lists the node variables the body reads; your joins bind them. |

```sql
-- every asset that 7 depends on, at any depth
SELECT b.NAME FROM NEO.N_ASSET a
JOIN NEO.DEPENDS_ON_REACH r ON r.SRC_ID = a.NODE_ID
JOIN NEO.N_ASSET b          ON r.DST_ID = b.NODE_ID
WHERE a.KEY = 7;
```

**Depth filters are pushed.** If a pattern has one variable-length relationship and a column `length(p)` (`HOPS`), a filter such as `HOPS <= 2` or `HOPS BETWEEN 1 AND 3` with integer literals becomes the length bound `*1..2` in Cypher. Without that bound, Neo4j would enumerate every path before filtering.

**Undirected tables.** `UNDIRECTED_TABLES = 'DEPENDS_ON'` adds `U_DEPENDS_ON`. Use it instead of `R_DEPENDS_ON UNION ALL` with the columns swapped: the union counts a self-loop twice, while Cypher and `U_` count it once (§5, trap 4).

## 3. What is pushed, and what costs time

A query that pushes completely costs about 0.1 s plus Neo4j's own time. The following cases fall back to Exasol, and their cost then grows with the size of the graph instead of the size of the answer:

| Situation | Instead |
|---|---|
| Joining a virtual table with a **local** Exasol table. Exasol never pushes these joins, so it scans the whole virtual table: 1.35 s for a five-row watch list against 200,000 units. | For a small key set, write the keys as an `IN` list (0.11 s). Generate the list from the local table in a first step, or have an agent rewrite the query. For a large key set, accept the scan or materialise the graph side. |
| `EXISTS`, `NOT EXISTS`, `IN (subquery)`, scalar subqueries | Exasol does not push them. They are cheap only when each side is selective on its own. Prefer a join or a `LEFT JOIN … IS NULL`. |
| Functions the adapter does not translate (e.g. `COALESCE`, `TRIM`, date functions), date and timestamp literals, window functions | Exasol evaluates them after the pushed part. Translated: comparisons, `BETWEEN`, `IN` lists, `LIKE`, `IS [NOT] NULL`, `AND`/`OR`/`NOT`, `COUNT` (also `DISTINCT`), `SUM`, `MIN`, `MAX`, `AVG`, `LOWER`, `UPPER`, `SUBSTR`, `\|\|`, `+ - * /` and `CASE`. |
| SQL recursion (`CONNECT BY`) over a relationship table | Exasol reads the whole relationship type and runs the recursion itself (§8). Prefer a pattern table with a `HOPS` filter, or the `REACH` script. |
| `COUNT(*)` over a `UNION ALL` that contains a virtual table | Do not write it: it hits an Exasol bug (§6). |

When the adapter cannot express a query as one statement, it does not fail. It falls back in this order:

1. **cypher**: one Cypher statement;
2. **split**: one statement per connected part, joined in Exasol;
3. **tables**: each table read with its own filters, then joined in Exasol;
4. **empty**: a provably empty result.

`EXPLAIN VIRTUAL` shows which rung was used. The answer is the same on every rung. Only the cost differs.

## 4. The semantic contract

Cypher and SQL disagree on some values. The adapter always gives **Exasol's** answer, the one a local table with the same data would give:

| # | Where they differ | Cypher | What you get |
|---|---|---|---|
| S1 | Empty string | a value | NULL |
| S2 | NaN | a value | NULL |
| S3 | `SUM` over no values | 0 | NULL |
| S4 | NULL ordering | NULL sorts as the largest value | your `NULLS FIRST/LAST`, or Exasol's default |
| S5 | `IN` list with a NULL member | NULL | the NULL member is ignored |
| S6 | Result types | — | Exasol's: `COUNT` is `DECIMAL(18,0)`; `SUM` over `DECIMAL(p,s)` is `DECIMAL(min(36, p+11), s)` |
| S7 | `LIKE` | — | Exasol's `%`, `_` and `ESCAPE` |
| S8 | Relationship reuse | one pattern never binds a relationship twice | SQL semantics: two joins may bind the same relationship (§5, trap 1) |
| S9 | Path semantics | trail | as the pattern table declares |
| S10 | Element IDs | stable within one transaction | compared only within one pushed statement (§5, trap 5) |
| S11 | Lists | values | text such as `["a", "b"]`; one row per element in `L_<LABEL>_<PROPERTY>` |
| S12 | Names containing `\` | — | not mapped. Neo4j expands `\uXXXX` even inside backticks, so such names cannot be quoted safely. |
| S13 | `LOWER`/`UPPER` | full Unicode rules | translated to `toLower`/`toUpper`. The results differ from Exasol's for a few characters (`ß`, `ẞ`, `İ`, a final `σ`). |

## 5. Semantic traps

These differences are confirmed by the test suites. Know them before porting a Cypher query to SQL.

1. **Relationship reuse.** Within one pattern, `MATCH (a)-[r1:R]->(b)-[r2:R]->(c)` never binds `r1` and `r2` to the same relationship. Two SQL joins on `R_R` can. To keep Cypher's meaning, add `r1.REL_ID <> r2.REL_ID`. Variable-length pattern tables keep Cypher's semantics on their own.
2. **NaN and empty strings become NULL** (S1, S2). So `WHERE NAME = ''` finds nothing. Use `WHERE NAME IS NULL`, which also finds the empty names.
3. **Enumerated types.** Writing a query once per label or type and taking the `UNION ALL` returns rows for types that have no matches, for example a count of 0. `N_ANY` and `R_ANY` (filter on `LABELS` or `TYPE`) return only what exists.
4. **Undirected self-loops.** `R_T UNION ALL` the same table with start and end swapped counts a self-loop twice. `U_<TYPE>` and an undirected pattern table count it once, as Cypher does.
5. **Element IDs are not keys.** `NODE_ID` and `REL_ID` are Neo4j element IDs. They are safe for joins **inside one query** that pushes as one statement. They are not safe for:
   - persisting;
   - joining with other systems;
   - comparing across queries;
   - queries that fall back to the split or tables rung, which run several statements.

   Neo4j may reuse an ID after a delete. Use a business key (`N_ASSET.KEY`) for anything that outlives the query.
6. **`CONNECT BY NOCYCLE` is not a trail.** Cypher never uses a relationship twice in one path. `CONNECT BY NOCYCLE` emits the row that repeats an edge once, marked `CONNECT_BY_ISCYCLE = 1`, and stops there. Add `WHERE CONNECT_BY_ISCYCLE = 0` to get Cypher's paths (§8).

## 6. An Exasol bug: aggregates over `UNION ALL`

This Exasol core bug is not in the adapter. A global aggregate over a `UNION ALL` that contains a virtual table aborts the SQL session:

```sql
SELECT COUNT(*) FROM (SELECT KEY FROM NEO.N_ASSET UNION ALL SELECT ID FROM LOCAL_T);   -- session lost
```

The database survives, but the session does not. Aggregate each branch on its own and add the results:

```sql
SELECT (SELECT COUNT(*) FROM NEO.N_ASSET) + (SELECT COUNT(*) FROM LOCAL_T);
```

The same applies to `SUM`, `MIN` and `MAX` over such a union. Semantic Views avoids this case, because it aggregates each fact branch separately. A probe in the repository checks whether the bug is still present in your Exasol version (operations guide, §7).

## 7. Semantic Views

An [Exasol Semantic Views](https://github.com/exasol-labs/exasol-semantic-views) model can use the graph as a dimension. Expose a view over the virtual schema keyed by a business key, then relate the local facts to it. The repository's `examples/esv/` is a complete, tested example:

- `01_source.sql`:
  - a local `WORK_ORDERS` spine;
  - the view `ASSET_GRAPH`, which reads the asset name and the number of `DEPENDS_ON` edges from Neo4j at query time.
- `02_model.sql`: the model `neo4j_demo`, with the relationship `work_order → asset` on `ASSET_KEY`, never on `NODE_ID`.
- `03_query.sql`: `SELECT dependency_count, total_cost_eur FROM SEM_NEO4J_DEMO.MAINTENANCE GROUP BY dependency_count`.

Run it with `python -I examples/esv/run.py --drop`, using a Python that has pyexasol. It creates the model, queries it and removes everything again. It needs the Semantic Views extension and the test suites' virtual schema `NEO4J_CAT` over the fixture graph (`make e2e-catalogue` creates it); to try it on your own graph, change the schema and the label in `01_source.sql`.

## 8. Hierarchical queries: `CONNECT BY`

Exasol's `CONNECT BY` works on virtual tables, with its whole family:
- `START WITH`;
- `NOCYCLE`;
- `PRIOR`;
- `LEVEL`;
- `CONNECT_BY_ROOT`;
- `SYS_CONNECT_BY_PATH`;
- `CONNECT_BY_ISLEAF`;
- `CONNECT_BY_ISCYCLE`.

Use it for questions that no pattern table answers: ancestors, leaves, cycles, or an attribute collected along the path.

```sql
-- Every chain of dependencies from asset 41, with the criticality of each step.
SELECT CONNECT_BY_ROOT SRC AS ROOT_KEY, DST, LEVEL AS HOPS,
       SYS_CONNECT_BY_PATH(DST, '/') AS TRAIL, SYS_CONNECT_BY_PATH(CRIT, ' > ') AS CRITICALITY,
       CONNECT_BY_ISLEAF AS LEAF
FROM (SELECT a.KEY AS SRC, b.KEY AS DST, d.CRITICALITY AS CRIT
      FROM NEO.N_ASSET a
      JOIN NEO.R_DEPENDS_ON d ON d.START_ID = a.NODE_ID
      JOIN NEO.N_ASSET b      ON b.NODE_ID  = d.END_ID) e
WHERE CONNECT_BY_ISCYCLE = 0
START WITH SRC = 41
CONNECT BY NOCYCLE PRIOR DST = SRC;
```

Use business keys (`KEY`) in the edge set, not element IDs. The edge set pushes as one Cypher statement. On the test graph this query returns the same six paths from asset 41 as Cypher's `DEPENDS_ON_PATHS`.

### What it costs

**Exasol never pushes `CONNECT BY`.** The virtual-schema protocol has no form for it: for a full hierarchical query, the adapter receives only `SELECT * FROM <table>`, not even the `START WITH` filter. Exasol reads the whole edge set, then walks it.

| Relationship type | `CONNECT BY` | Pattern table or `REACH` |
|---|---|---|
| a few thousand edges (assets) | about 0.1 s: fine | about 0.1 s |
| 600,000 edges (units), depth 3 from one unit | 1.17 s | `FEEDS_REACH3`: 0.09 s; `REACH`: 0.33 s |

Filters **inside** the edge set do push, for example `WHERE d.CRITICALITY = 'HIGH'`. Use them to shrink what is read. A `LEVEL <= n` condition limits the depth of the walk, not the amount read.

### How its semantics compare with Cypher

| | `CONNECT BY` | Cypher (pattern tables) |
|---|---|---|
| A path reaches an edge it already used | with `NOCYCLE`, the repeating row is emitted once, with `CONNECT_BY_ISCYCLE = 1` and `CONNECT_BY_ISLEAF = 1`, and not expanded. Without `NOCYCLE`, the query fails ("CONNECT BY loop in user data"). | never: each relationship at most once per path (trail) |
| Equal to Cypher's trails | `WHERE CONNECT_BY_ISCYCLE = 0` | — |
| A node visited twice through different edges | allowed (it is a row-level, not a node-level, check) | allowed (trail) |
| `CONNECT_BY_ISLEAF` with the cycle rows filtered out | a path's last row can show `0`, because its only child is the filtered cycle row | — |

Example: edges 1: 1→2, 2: 2→3, 3: 3→1, 4: 3→3, starting at node 1. `CONNECT BY NOCYCLE` returns the paths `/1`, `/1/2`, `/1/2/3`, `/1/2/4`, `/1/2/4/3` (the trails). It also returns `/1/2/3/1`, `/1/2/4/4` and `/1/2/4/3/1`, each with `CONNECT_BY_ISCYCLE = 1`.

### Restrictions

- `ORDER SIBLINGS BY` is not Exasol syntax. Order with `ORDER BY` on `SYS_CONNECT_BY_PATH(…)` instead.
- `DISTINCT`, `GROUP BY` and `PREFERRING` are refused at the level of the `CONNECT BY` ("CONNECT BY primitive in GROUP BY"). Wrap the hierarchy in a derived table and aggregate outside it.

### Bounded reachability on large graphs: the `REACH` script

For "everything within k hops of this node" on a large relationship type, without a published pattern table, a small Lua script expands one level at a time. Each level is one pushed query, with the frontier as an `IN` list:
- it reads only the frontier's edges;
- it returns each reachable node once, with its fewest hops (breadth-first, not one row per path).

```sql
CREATE OR REPLACE LUA SCRIPT NEO4J_VS.REACH(vs, node_table, key_column, rel_table, start_key, max_depth) RETURNS TABLE AS
-- Nodes reachable from one node in 1..max_depth hops, with the fewest hops to each: one pushed query per level.
--   EXECUTE SCRIPT NEO4J_VS.REACH('NEO', 'N_UNIT', 'UID', 'R_FEEDS', 12345, 3)
local MAX_FRONTIER = 10000
local n = quote(vs) .. '.' .. quote(node_table)
local r = quote(vs) .. '.' .. quote(rel_table)
local k = quote(key_column)
if tonumber(start_key) == nil then error('start_key must be a number') end
local seen, frontier, out = {[tostring(start_key)] = true}, {tostring(start_key)}, {}
for level = 1, max_depth do
  if #frontier == 0 then break end
  if #frontier > MAX_FRONTIER then error('the frontier at level ' .. level .. ' has ' .. #frontier .. ' nodes; lower max_depth') end
  local ok, res = pquery('SELECT DISTINCT b.' .. k .. ' FROM ' .. n .. ' a JOIN ' .. r .. ' e ON e."START_ID" = a."NODE_ID" JOIN '
                         .. n .. ' b ON b."NODE_ID" = e."END_ID" WHERE a.' .. k .. ' IN (' .. table.concat(frontier, ', ') .. ')')
  if not ok then error(res.error_message) end
  frontier = {}
  for i = 1, #res do
    local key = tostring(res[i][1])
    if not seen[key] then
      seen[key] = true
      frontier[#frontier + 1] = key
      out[#out + 1] = {res[i][1], level}
    end
  end
end
return out, 'NODE_KEY DECIMAL(36,0), HOPS DECIMAL(9,0)'
/
```

```sql
EXECUTE SCRIPT NEO4J_VS.REACH('NEO', 'N_UNIT', 'UID', 'R_FEEDS', 12345, 3);   -- 39 nodes, 0.33 s
```

The script quotes its identifiers and accepts only a numeric start key and numeric keys. It stops when a frontier passes 10,000 nodes.

Its result cannot be nested in further SQL, because `EXECUTE SCRIPT` returns a result set, not a table. Use it from agents, dashboards and ETL, or keep the result in a table.

