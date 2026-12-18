"""The expressiveness catalogue (51 cases), ported unchanged from the prototype's `expressiveness.py`.

Each case is a question as native Cypher (the reference, run through NEO4J_SCAN) and as SQL over the virtual
schema. `expect` is "equal", or "differs" for a documented semantic difference (§4 of the plan); `sql=None`
marks a question with no SQL form. Run by `catalogue.py`.
"""
# fmt: off
WATCH = [12345, 777, 4242, 99999, 150000]


def case(cid, title, cypher, emits, sql, note="", expect="equal", pushed=()):
    """`sql` names the virtual schema `{s}` and the watch-list's schema `{w}`. `pushed`: text every pushdown
    must contain together (the translation the case exists to check), and the plan must be one Cypher statement."""
    return dict(id=cid, title=title, cypher=cypher, emits=emits, sql=sql, note=note, expect=expect, pushed=pushed)


X01_CYPHER = """MATCH (a:Asset)
OPTIONAL MATCH (up:Asset)-[:DEPENDS_ON*1..]->(a) WHERE up <> a
WITH a, count(DISTINCT up) AS impact
CALL {
  WITH a
  MATCH (x:Asset) WHERE x <> a
  MATCH p = shortestPath((x)-[:DEPENDS_ON*1..]->(a))
  RETURN max(length(p)) AS depth
}
WITH a, impact, depth,
     COUNT { (:Asset)-[:DEPENDS_ON {criticality: 'HIGH'}]->(a) } AS high_in,
     EXISTS { (a)-[:DEPENDS_ON]->(:Supplier) } AS supplier_dep,
     COLLECT { MATCH (a)-[:HAS_TYPE]->(:Class)-[:SUBCLASS_OF*0..]->(c:Class)
               RETURN DISTINCT c.iri AS iri ORDER BY iri } AS classes
RETURN a.key AS c0, a.name AS c1, impact AS c2, depth AS c3, high_in AS c4, supplier_dep AS c5,
       'Equipment' IN classes AS c6,
       reduce(s = '', x IN classes | s + CASE s WHEN '' THEN '' ELSE ',' END + x) AS c7,
       CASE WHEN impact >= 3 OR high_in >= 2 THEN 'critical'
            WHEN impact > 0 THEN 'watch' ELSE 'leaf' END AS c8
ORDER BY impact DESC, a.key
LIMIT 5"""

X01_SQL = """WITH
impact AS (      -- variable-length dependents (pattern table)
  SELECT d.NODE_ID, COUNT(DISTINCT u.NODE_ID) AS IMPACT
  FROM {s}.N_ASSET d
  JOIN {s}.DEPENDS_ON_REACH r ON r.DST_ID = d.NODE_ID
  JOIN {s}.N_ASSET u ON u.NODE_ID = r.SRC_ID
  WHERE u.NODE_ID <> d.NODE_ID
  GROUP BY d.NODE_ID),
depth AS (       -- longest of the shortest paths into each asset (pattern table)
  SELECT s.DST_ID AS NODE_ID, MAX(s.HOPS) AS DEPTH
  FROM {s}.DEPENDS_ON_SHORTEST s
  GROUP BY s.DST_ID),
high_in AS (     -- COUNT { } subquery
  SELECT r.END_ID AS NODE_ID, COUNT(*) AS HIGH_IN
  FROM {s}.N_ASSET x JOIN {s}.R_DEPENDS_ON r ON r.START_ID = x.NODE_ID
  WHERE r.CRITICALITY = 'HIGH'
  GROUP BY r.END_ID),
supplier AS (    -- EXISTS { } subquery
  SELECT DISTINCT r.START_ID AS NODE_ID
  FROM {s}.R_DEPENDS_ON r JOIN {s}.N_SUPPLIER p ON p.NODE_ID = r.END_ID),
classes AS (     -- COLLECT { } over the ontology closure (pattern table)
  SELECT t.ASSET_ID AS NODE_ID,
         GROUP_CONCAT(k.IRI ORDER BY k.IRI SEPARATOR ',') AS CLASSES,
         MAX(CASE WHEN k.IRI = 'Equipment' THEN 1 ELSE 0 END) = 1 AS IS_EQUIPMENT
  FROM {s}.EFFECTIVE_TYPE t JOIN {s}.N_CLASS k ON k.NODE_ID = t.CLASS_ID
  GROUP BY t.ASSET_ID)
SELECT a.KEY, a.NAME,
       COALESCE(i.IMPACT, 0) AS IMPACT,
       d.DEPTH,
       COALESCE(h.HIGH_IN, 0) AS HIGH_IN,
       s.NODE_ID IS NOT NULL AS SUPPLIER_DEP,
       COALESCE(c.IS_EQUIPMENT, FALSE) AS IS_EQUIPMENT,
       c.CLASSES,
       CASE WHEN COALESCE(i.IMPACT, 0) >= 3 OR COALESCE(h.HIGH_IN, 0) >= 2 THEN 'critical'
            WHEN COALESCE(i.IMPACT, 0) > 0 THEN 'watch' ELSE 'leaf' END AS TIER
FROM {s}.N_ASSET a
LEFT JOIN impact   i ON i.NODE_ID = a.NODE_ID
LEFT JOIN depth    d ON d.NODE_ID = a.NODE_ID
LEFT JOIN high_in  h ON h.NODE_ID = a.NODE_ID
LEFT JOIN supplier s ON s.NODE_ID = a.NODE_ID
LEFT JOIN classes  c ON c.NODE_ID = a.NODE_ID
ORDER BY IMPACT DESC, a.KEY
LIMIT 5"""

CASES = [
    # ------------------------------------------------------------------ common
    case("C01", "Node lookup by property",
         "MATCH (a:Asset {key: 7}) RETURN a.name AS c0, a.score AS c1", "N VARCHAR(2000), S DOUBLE",
         "SELECT NAME, SCORE FROM {s}.N_ASSET WHERE KEY = 7"),
    case("C02", "String predicates (STARTS WITH, CONTAINS a wildcard character)",
         "MATCH (a:Asset) WHERE a.name STARTS WITH 'Pump' OR a.name CONTAINS '%' RETURN a.key AS c0", "K DECIMAL(19,0)",
         "SELECT KEY FROM {s}.N_ASSET WHERE NAME LIKE 'Pump%' OR NAME LIKE '%\\%%' ESCAPE '\\'",
         "LIKE ... ESCAPE becomes a regular expression (P6): one Cypher statement", pushed=("=~",)),
    case("C03", "Case-insensitive match",
         "MATCH (a:Asset) WHERE toLower(a.name) STARTS WITH 'pump' RETURN a.key AS c0", "K DECIMAL(19,0)",
         "SELECT KEY FROM {s}.N_ASSET WHERE LOWER(NAME) LIKE 'pump%'",
         "LOWER becomes toLower (P6; S13 lists the few characters whose case maps differ)", pushed=("toLower(",)),
    case("C04", "Outgoing neighbours",
         "MATCH (:Asset {key: 7})-[:DEPENDS_ON]->(b:Asset) RETURN b.key AS c0", "K DECIMAL(19,0)",
         "SELECT b.KEY FROM {s}.N_ASSET a JOIN {s}.R_DEPENDS_ON r ON r.START_ID = a.NODE_ID "
         "JOIN {s}.N_ASSET b ON b.NODE_ID = r.END_ID WHERE a.KEY = 7"),
    case("C05", "Incoming neighbours with a relationship property",
         "MATCH (a:Asset)-[r:DEPENDS_ON]->(:Asset {key: 17}) RETURN a.key AS c0, r.criticality AS c1",
         "K DECIMAL(19,0), C VARCHAR(2000)",
         "SELECT a.KEY, r.CRITICALITY FROM {s}.N_ASSET a JOIN {s}.R_DEPENDS_ON r ON r.START_ID = a.NODE_ID "
         "JOIN {s}.N_ASSET b ON b.NODE_ID = r.END_ID WHERE b.KEY = 17"),
    case("C06a", "Undirected neighbours, written as a UNION of both directions",
         "MATCH (:Asset {key: 7})-[:DEPENDS_ON]-(b) RETURN b.key AS c0", "K DECIMAL(19,0)",
         "SELECT b.KEY FROM {s}.N_ASSET a JOIN {s}.R_DEPENDS_ON r ON r.START_ID = a.NODE_ID "
         "LEFT JOIN {s}.N_ASSET b ON b.NODE_ID = r.END_ID WHERE a.KEY = 7 UNION ALL "
         "SELECT b.KEY FROM {s}.N_ASSET a JOIN {s}.R_DEPENDS_ON r ON r.END_ID = a.NODE_ID "
         "LEFT JOIN {s}.N_ASSET b ON b.NODE_ID = r.START_ID WHERE a.KEY = 7",
         "two pushdowns; a self-loop would appear twice (Cypher: once)"),
    case("C06b", "Undirected neighbours, through an undirected pattern table",
         "MATCH (:Asset {key: 7})-[:DEPENDS_ON]-(b) RETURN b.key AS c0", "K DECIMAL(19,0)",
         "SELECT b.KEY FROM {s}.N_ASSET a JOIN {s}.DEPENDS_ON_UNDIRECTED u ON u.A_ID = a.NODE_ID "
         "LEFT JOIN {s}.N_ASSET b ON b.NODE_ID = u.B_ID WHERE a.KEY = 7"),
    case("C06c", "Undirected neighbours, through U_DEPENDS_ON (UNDIRECTED_TABLES)",
         "MATCH (:Asset {key: 7})-[:DEPENDS_ON]-(b) RETURN b.key AS c0", "K DECIMAL(19,0)",
         "SELECT b.KEY FROM {s}.N_ASSET a JOIN {s}.U_DEPENDS_ON u ON u.START_ID = a.NODE_ID "
         "LEFT JOIN {s}.N_ASSET b ON b.NODE_ID = u.END_ID WHERE a.KEY = 7",
         "U_<TYPE> reads each relationship in both directions, a self-loop once (P6)", pushed=("`DEPENDS_ON`]-(",)),
    case("C07", "Out-degree including zero (OPTIONAL MATCH + count)",
         "MATCH (a:Asset) OPTIONAL MATCH (a)-[r:DEPENDS_ON]->() RETURN a.key AS c0, count(r) AS c1",
         "K DECIMAL(19,0), N DECIMAL(18,0)",
         "SELECT a.KEY, COUNT(r.REL_ID) FROM {s}.N_ASSET a LEFT JOIN {s}.R_DEPENDS_ON r ON r.START_ID = a.NODE_ID GROUP BY a.KEY"),
    case("C08", "Top-5 units by out-degree (600k edges)",
         "MATCH (a:Unit)-[:FEEDS]->() RETURN a.uid AS c0, count(*) AS c1 ORDER BY c1 DESC, c0 LIMIT 5",
         "U DECIMAL(19,0), N DECIMAL(18,0)",
         "SELECT a.UID, COUNT(*) AS N FROM {s}.N_UNIT a JOIN {s}.R_FEEDS r ON r.START_ID = a.NODE_ID "
         "GROUP BY a.UID ORDER BY N DESC, a.UID LIMIT 5"),
    case("C09", "Sum and average of a relationship property per plant",
         "MATCH (a:Unit)-[r:FEEDS]->() RETURN a.plant AS c0, sum(r.w) AS c1, avg(r.w) AS c2",
         "P VARCHAR(2000), S DECIMAL(36,0), A DOUBLE",
         "SELECT a.PLANT, SUM(r.W), AVG(r.W) FROM {s}.N_UNIT a JOIN {s}.R_FEEDS r ON r.START_ID = a.NODE_ID GROUP BY a.PLANT",
         "AVG is translated, grouping in two phases on the normalised plant (P6)", pushed=("toFloat(sum(", " AS k0")),
    case("C10", "Two hops from one unit",
         "MATCH (:Unit {uid: 12345})-[:FEEDS]->()-[:FEEDS]->(c:Unit) RETURN c.uid AS c0", "U DECIMAL(19,0)",
         "SELECT c.UID FROM {s}.N_UNIT a JOIN {s}.R_FEEDS r1 ON r1.START_ID = a.NODE_ID "
         "JOIN {s}.R_FEEDS r2 ON r2.START_ID = r1.END_ID JOIN {s}.N_UNIT c ON c.NODE_ID = r2.END_ID WHERE a.UID = 12345"),
    case("C11", "Distinct two-hop neighbourhood size",
         "MATCH (:Unit {uid: 12345})-[:FEEDS]->()-[:FEEDS]->(c:Unit) RETURN count(DISTINCT c) AS c0", "N DECIMAL(18,0)",
         "SELECT COUNT(DISTINCT r2.END_ID) FROM {s}.N_UNIT a JOIN {s}.R_FEEDS r1 ON r1.START_ID = a.NODE_ID "
         "JOIN {s}.R_FEEDS r2 ON r2.START_ID = r1.END_ID WHERE a.UID = 12345"),
    case("C12", "Several labels on one node (a:Asset:Critical)",
         "MATCH (a:Asset:Critical) RETURN a.key AS c0", "K DECIMAL(19,0)",
         "SELECT a.KEY FROM {s}.N_ASSET a JOIN {s}.N_CRITICAL k ON k.NODE_ID = a.NODE_ID"),
    case("C13", "Label disjunction (n:Asset|Supplier)",
         "MATCH (n:Asset|Supplier) RETURN n.name AS c0", "N VARCHAR(2000)",
         "SELECT NAME FROM {s}.N_ASSET UNION ALL SELECT NAME FROM {s}.N_SUPPLIER",
         "one pushdown per label; overlapping labels need UNION on NODE_ID"),
    case("C14", "OPTIONAL MATCH with a property filter in the pattern",
         "MATCH (a:Asset) OPTIONAL MATCH (a)-[:DEPENDS_ON {criticality: 'HIGH'}]->(b) RETURN a.key AS c0, b.key AS c1",
         "A DECIMAL(19,0), B DECIMAL(19,0)",
         "SELECT a.KEY AS A, b.KEY AS B FROM {s}.N_ASSET a LEFT JOIN {s}.R_DEPENDS_ON r ON r.START_ID = a.NODE_ID AND r.CRITICALITY = 'HIGH' "
         "LEFT JOIN {s}.N_ASSET b ON b.NODE_ID = r.END_ID"),
    case("C15", "Pagination (ORDER BY, SKIP, LIMIT)",
         "MATCH (a:Asset) RETURN a.name AS c0 ORDER BY a.key SKIP 2 LIMIT 3", "N VARCHAR(2000)",
         "SELECT NAME FROM {s}.N_ASSET ORDER BY KEY LIMIT 3 OFFSET 2"),
    case("C16", "Missing property (IS NULL) on a property that holds NaN",
         "MATCH (a:Asset) WHERE a.score IS NULL RETURN a.key AS c0", "K DECIMAL(19,0)",
         "SELECT KEY FROM {s}.N_ASSET WHERE SCORE IS NULL",
         "Exasol has no NaN: the adapter maps NaN to NULL, so asset 9 counts as missing", expect="differs"),
    case("C17", "Ontology membership (is-a closure)",
         "MATCH (a:Asset)-[:HAS_TYPE]->(:Class)-[:SUBCLASS_OF*0..]->(:Class {iri: 'Equipment'}) RETURN DISTINCT a.key AS c0",
         "K DECIMAL(19,0)",
         "SELECT a.KEY FROM {s}.N_ASSET a JOIN {s}.EFFECTIVE_TYPE t ON t.ASSET_ID = a.NODE_ID "
         "JOIN {s}.N_CLASS k ON k.NODE_ID = t.CLASS_ID WHERE k.IRI = 'Equipment'"),

    # ------------------------------------------------------------------ intermediate
    case("I01", "EXISTS subquery (depends on any supplier)",
         "MATCH (a:Asset) WHERE EXISTS { (a)-[:DEPENDS_ON]->(:Supplier) } RETURN a.key AS c0", "K DECIMAL(19,0)",
         "SELECT a.KEY FROM {s}.N_ASSET a WHERE EXISTS (SELECT 1 FROM {s}.R_DEPENDS_ON r JOIN {s}.N_SUPPLIER p "
         "ON p.NODE_ID = r.END_ID WHERE r.START_ID = a.NODE_ID)",
         "Exasol does not push EXISTS: it scans both sides and joins locally"),
    case("I02", "Same question as a semi-join (DISTINCT)",
         "MATCH (a:Asset) WHERE EXISTS { (a)-[:DEPENDS_ON]->(:Supplier) } RETURN a.key AS c0", "K DECIMAL(19,0)",
         "SELECT DISTINCT a.KEY FROM {s}.N_ASSET a JOIN {s}.R_DEPENDS_ON r ON r.START_ID = a.NODE_ID "
         "JOIN {s}.N_SUPPLIER p ON p.NODE_ID = r.END_ID"),
    case("I03", "NOT EXISTS (assets with no outgoing dependency)",
         "MATCH (a:Asset) WHERE NOT EXISTS { (a)-[:DEPENDS_ON]->() } RETURN a.key AS c0", "K DECIMAL(19,0)",
         "SELECT a.KEY FROM {s}.N_ASSET a WHERE NOT EXISTS (SELECT 1 FROM {s}.R_DEPENDS_ON r WHERE r.START_ID = a.NODE_ID)"),
    case("I04", "Anti-join as LEFT JOIN ... IS NULL",
         "MATCH (a:Asset) WHERE NOT EXISTS { (a)-[:DEPENDS_ON]->() } RETURN a.key AS c0", "K DECIMAL(19,0)",
         "SELECT a.KEY FROM {s}.N_ASSET a LEFT JOIN {s}.R_DEPENDS_ON r ON r.START_ID = a.NODE_ID WHERE r.REL_ID IS NULL"),
    case("I05", "Friend-of-friend: 2 hops away but not a direct neighbour",
         "MATCH (a:Unit {uid: 12345})-[:FEEDS]->()-[:FEEDS]->(c:Unit) WHERE c <> a AND NOT (a)-[:FEEDS]->(c) "
         "RETURN DISTINCT c.uid AS c0", "U DECIMAL(19,0)",
         "SELECT DISTINCT c.UID FROM {s}.N_UNIT a JOIN {s}.R_FEEDS r1 ON r1.START_ID = a.NODE_ID "
         "JOIN {s}.R_FEEDS r2 ON r2.START_ID = r1.END_ID JOIN {s}.N_UNIT c ON c.NODE_ID = r2.END_ID "
         "WHERE a.UID = 12345 AND c.NODE_ID <> a.NODE_ID AND c.NODE_ID NOT IN "
         "(SELECT r.END_ID FROM {s}.N_UNIT x JOIN {s}.R_FEEDS r ON r.START_ID = x.NODE_ID WHERE x.UID = 12345)"),
    case("I06", "WITH chaining: aggregate, filter, then match further",
         "MATCH (a:Asset)-[:DEPENDS_ON]->() WITH a, count(*) AS d WHERE d > 1 "
         "MATCH (a)-[:HAS_TYPE]->(k:Class) RETURN a.key AS c0, d AS c1, k.iri AS c2",
         "K DECIMAL(19,0), D DECIMAL(18,0), I VARCHAR(2000)",
         "WITH deg AS (SELECT a.NODE_ID, a.KEY, COUNT(*) AS D FROM {s}.N_ASSET a JOIN {s}.R_DEPENDS_ON r "
         "ON r.START_ID = a.NODE_ID GROUP BY a.NODE_ID, a.KEY HAVING COUNT(*) > 1) "
         "SELECT deg.KEY, deg.D, k.IRI FROM deg JOIN {s}.R_HAS_TYPE h ON h.START_ID = deg.NODE_ID "
         "JOIN {s}.N_CLASS k ON k.NODE_ID = h.END_ID",
         "the CTE pushes as one Cypher; its join to the rest happens in Exasol"),
    case("I07", "collect() into a list",
         "MATCH (a:Asset)-[:DEPENDS_ON]->(b:Asset) WITH a.key AS k, b.key AS bk ORDER BY bk "
         "WITH k, collect(toString(bk)) AS l RETURN k AS c0, reduce(s = head(l), x IN tail(l) | s + ',' + x) AS c1",
         "K DECIMAL(19,0), L VARCHAR(2000)",
         "SELECT a.KEY, GROUP_CONCAT(b.KEY ORDER BY b.KEY SEPARATOR ',') FROM {s}.N_ASSET a "
         "JOIN {s}.R_DEPENDS_ON r ON r.START_ID = a.NODE_ID JOIN {s}.N_ASSET b ON b.NODE_ID = r.END_ID GROUP BY a.KEY",
         "a list becomes a string; GROUP_CONCAT runs in Exasol"),
    case("I08", "UNWIND a list property",
         "MATCH (a:Asset) UNWIND a.tags AS t RETURN a.key AS c0, t AS c1", "K DECIMAL(19,0), T VARCHAR(2000)",
         "SELECT a.KEY, t.ITEM FROM {s}.N_ASSET a JOIN {s}.L_ASSET_TAGS t ON t.NODE_ID = a.NODE_ID",
         "the list table L_ASSET_TAGS has one row per element (P6); an empty list has none", pushed=("UNWIND range(",)),
    case("I08b", "The first element of a list, by position",
         "MATCH (a:Asset) WHERE size(a.tags) > 0 RETURN a.key AS c0, a.tags[0] AS c1", "K DECIMAL(19,0), T VARCHAR(2000)",
         "SELECT a.KEY, t.ITEM FROM {s}.N_ASSET a JOIN {s}.L_ASSET_TAGS t ON t.NODE_ID = a.NODE_ID WHERE t.POS = 1",
         "POS counts from 1, as SQL does", pushed=("UNWIND range(",)),
    case("I09", "Top-2 per group (window function)",
         "MATCH (u:Unit)-[r:FEEDS]->() WHERE u.plant IN ['P0', 'P1'] WITH u.plant AS p, u.uid AS id, sum(r.w) AS w "
         "ORDER BY w DESC, id WITH p, collect([id, w])[0..2] AS top UNWIND top AS t RETURN p AS c0, t[0] AS c1, t[1] AS c2",
         "P VARCHAR(2000), U DECIMAL(19,0), W DECIMAL(36,0)",
         "SELECT PLANT, UID, W FROM (SELECT a.PLANT, a.UID, SUM(r.W) AS W FROM {s}.N_UNIT a JOIN {s}.R_FEEDS r "
         "ON r.START_ID = a.NODE_ID WHERE a.PLANT IN ('P0', 'P1') GROUP BY a.PLANT, a.UID) "
         "QUALIFY ROW_NUMBER() OVER (PARTITION BY PLANT ORDER BY W DESC, UID) <= 2",
         "SQL is the more natural language here; the window runs in Exasol over one pushed aggregate"),
    case("I10", "CASE bucketing with counts",
         "MATCH (a:Asset) WITH CASE WHEN a.score > 0 THEN 'positive' WHEN a.score <= 0 THEN 'non-positive' "
         "ELSE 'unknown' END AS b RETURN b AS c0, count(*) AS c1", "B VARCHAR(20), N DECIMAL(18,0)",
         "SELECT CASE WHEN SCORE > 0 THEN 'positive' WHEN SCORE <= 0 THEN 'non-positive' ELSE 'unknown' END AS B, COUNT(*) "
         "FROM {s}.N_ASSET GROUP BY CASE WHEN SCORE > 0 THEN 'positive' WHEN SCORE <= 0 THEN 'non-positive' ELSE 'unknown' END",
         "CASE is translated and grouped on in Cypher (P6). NaN scores: Exasol reads NaN as NULL (S2), Cypher's "
         "comparisons with NaN are false: both answer 'unknown'", pushed=("CASE WHEN",)),
    case("I11a", "Closed 2-cycle a->b->a, SQL written naively",
         "MATCH (a)-[r1:DEPENDS_ON]->(b)-[r2:DEPENDS_ON]->(a) RETURN r1.dep_key AS c0, r2.dep_key AS c1",
         "X VARCHAR(2000), Y VARCHAR(2000)",
         "SELECT r1.DEP_KEY AS X, r2.DEP_KEY AS Y FROM {s}.R_DEPENDS_ON r1 JOIN {s}.R_DEPENDS_ON r2 "
         "ON r2.START_ID = r1.END_ID AND r2.END_ID = r1.START_ID",
         "Cypher's single pattern never reuses a relationship; SQL joins may (self-loop d4 matches twice)", expect="differs"),
    case("I11b", "Closed 2-cycle with relationship uniqueness made explicit",
         "MATCH (a)-[r1:DEPENDS_ON]->(b)-[r2:DEPENDS_ON]->(a) RETURN r1.dep_key AS c0, r2.dep_key AS c1",
         "X VARCHAR(2000), Y VARCHAR(2000)",
         "SELECT r1.DEP_KEY AS X, r2.DEP_KEY AS Y FROM {s}.R_DEPENDS_ON r1 JOIN {s}.R_DEPENDS_ON r2 "
         "ON r2.START_ID = r1.END_ID AND r2.END_ID = r1.START_ID WHERE r1.REL_ID <> r2.REL_ID"),
    case("I12a", "Reachable in 1..3 hops, as a UNION of fixed-length joins",
         "MATCH (:Unit {uid: 12345})-[:FEEDS*1..3]->(d:Unit) RETURN count(DISTINCT d) AS c0", "N DECIMAL(18,0)",
         "SELECT COUNT(*) FROM (SELECT DISTINCT d FROM ("
         "SELECT r1.END_ID d FROM {s}.N_UNIT a JOIN {s}.R_FEEDS r1 ON r1.START_ID = a.NODE_ID WHERE a.UID = 12345 UNION ALL "
         "SELECT r2.END_ID FROM {s}.N_UNIT a JOIN {s}.R_FEEDS r1 ON r1.START_ID = a.NODE_ID JOIN {s}.R_FEEDS r2 "
         "ON r2.START_ID = r1.END_ID WHERE a.UID = 12345 UNION ALL "
         "SELECT r3.END_ID FROM {s}.N_UNIT a JOIN {s}.R_FEEDS r1 ON r1.START_ID = a.NODE_ID JOIN {s}.R_FEEDS r2 "
         "ON r2.START_ID = r1.END_ID JOIN {s}.R_FEEDS r3 ON r3.START_ID = r2.END_ID WHERE a.UID = 12345))",
         "three pushdowns; a plain COUNT(*) over the UNION ALL would hit BUG-001"),
    case("I12b", "Reachable in 1..3 hops, through a pattern table",
         "MATCH (:Unit {uid: 12345})-[:FEEDS*1..3]->(d:Unit) RETURN count(DISTINCT d) AS c0", "N DECIMAL(18,0)",
         "SELECT COUNT(*) FROM {s}.N_UNIT a JOIN {s}.FEEDS_REACH3 x ON x.SRC_ID = a.NODE_ID WHERE a.UID = 12345"),
    case("I13a", "Fusion: graph joined to a local Exasol table of unit ids",
         f"MATCH (u:Unit)-[:FEEDS]->() WHERE u.uid IN {WATCH} RETURN u.uid AS c0, count(*) AS c1",
         "U DECIMAL(19,0), N DECIMAL(18,0)",
         "SELECT u.UID, COUNT(*) FROM {w}.WATCHLIST w JOIN {s}.N_UNIT u ON u.UID = w.UID "
         "JOIN {s}.R_FEEDS r ON r.START_ID = u.NODE_ID GROUP BY u.UID",
         "joins with local tables are not pushed: Exasol pulls every unit and every edge"),
    case("I13b", "Fusion with the local keys inlined as an IN list",
         f"MATCH (u:Unit)-[:FEEDS]->() WHERE u.uid IN {WATCH} RETURN u.uid AS c0, count(*) AS c1",
         "U DECIMAL(19,0), N DECIMAL(18,0)",
         f"SELECT u.UID, COUNT(*) FROM {{s}}.N_UNIT u JOIN {{s}}.R_FEEDS r ON r.START_ID = u.NODE_ID "
         f"WHERE u.UID IN ({', '.join(map(str, WATCH))}) GROUP BY u.UID"),
    case("I14", "Correlated scalar subquery (in-degree per asset)",
         "MATCH (a:Asset) RETURN a.key AS c0, COUNT { ()-[:DEPENDS_ON]->(a) } AS c1", "K DECIMAL(19,0), N DECIMAL(18,0)",
         "SELECT a.KEY, (SELECT COUNT(*) FROM {s}.R_DEPENDS_ON r WHERE r.END_ID = a.NODE_ID) FROM {s}.N_ASSET a"),

    # ------------------------------------------------------------------ advanced
    case("A01", "Unbounded reachability (transitive closure)",
         "MATCH (:Asset {key: 42})-[:DEPENDS_ON*1..]->(d) RETURN DISTINCT d.key AS c0, d.name AS c1",
         "K DECIMAL(19,0), N VARCHAR(2000)",
         "SELECT b.KEY, COALESCE(b.NAME, p.NAME) FROM {s}.N_ASSET a JOIN {s}.DEPENDS_ON_REACH x ON x.SRC_ID = a.NODE_ID "
         "LEFT JOIN {s}.N_ASSET b ON b.NODE_ID = x.DST_ID LEFT JOIN {s}.N_SUPPLIER p ON p.NODE_ID = x.DST_ID WHERE a.KEY = 42"),
    case("A02", "Unbounded reachability with SQL recursion (CONNECT BY), no pattern table",
         "MATCH (:Asset {key: 42})-[:DEPENDS_ON*1..]->(d:Asset) RETURN DISTINCT d.key AS c0", "K DECIMAL(19,0)",
         "SELECT DISTINCT b.KEY FROM (SELECT r.END_ID FROM {s}.R_DEPENDS_ON r "
         "START WITH r.START_ID = (SELECT NODE_ID FROM {s}.N_ASSET WHERE KEY = 42) "
         "CONNECT BY NOCYCLE PRIOR r.END_ID = r.START_ID) x JOIN {s}.N_ASSET b ON b.NODE_ID = x.END_ID",
         "recursion runs in Exasol over a full scan of the relationship type"),
    case("A03", "Shortest path length between two nodes",
         "MATCH p = shortestPath((:Asset {key: 42})-[:DEPENDS_ON*1..]->(:Asset {key: 17})) RETURN length(p) AS c0",
         "H DECIMAL(9,0)",
         "SELECT s.HOPS FROM {s}.DEPENDS_ON_SHORTEST s JOIN {s}.N_ASSET a ON s.SRC_ID = a.NODE_ID "
         "JOIN {s}.N_ASSET b ON s.DST_ID = b.NODE_ID WHERE a.KEY = 42 AND b.KEY = 17"),
    case("A04", "Shortest path from one source to every reachable asset, with the path",
         "MATCH (a:Asset {key: 42}), (b:Asset) WHERE a <> b MATCH p = shortestPath((a)-[:DEPENDS_ON*1..]->(b)) "
         "RETURN b.key AS c0, length(p) AS c1, reduce(t = '', x IN nodes(p) | t + '/' + toString(x.key)) AS c2",
         "K DECIMAL(19,0), H DECIMAL(9,0), P VARCHAR(2000)",
         "SELECT b.KEY, s.HOPS, s.PATH FROM {s}.N_ASSET a JOIN {s}.N_ASSET b ON a.NODE_ID <> b.NODE_ID "
         "JOIN {s}.DEPENDS_ON_SHORTEST s ON s.SRC_ID = a.NODE_ID AND s.DST_ID = b.NODE_ID WHERE a.KEY = 42"),
    case("A05", "Count all paths between two nodes, by length",
         "MATCH p = (:Asset {key: 42})-[:DEPENDS_ON*1..]->(:Asset {key: 17}) RETURN length(p) AS c0, count(*) AS c1",
         "H DECIMAL(9,0), N DECIMAL(18,0)",
         "SELECT x.HOPS, COUNT(*) FROM {s}.N_ASSET a JOIN {s}.DEPENDS_ON_PATHS x ON x.SRC_ID = a.NODE_ID "
         "JOIN {s}.N_ASSET b ON b.NODE_ID = x.DST_ID WHERE a.KEY = 42 AND b.KEY = 17 GROUP BY x.HOPS"),
    case("A06", "Enumerate the paths themselves",
         "MATCH p = (:Asset {key: 41})-[:DEPENDS_ON*1..]->() "
         "RETURN reduce(t = '', x IN nodes(p) | t + '/' + coalesce(toString(x.key), x.name)) AS c0",
         "P VARCHAR(2000)",
         "SELECT x.PATH FROM {s}.N_ASSET a JOIN {s}.DEPENDS_ON_PATHS x ON x.SRC_ID = a.NODE_ID WHERE a.KEY = 41"),
    case("A07", "Quantified path pattern with a filter on every step",
         "MATCH (:Unit {uid: 12345}) (()-[r:FEEDS WHERE r.w >= 2]->()){1,3} (d:Unit) RETURN count(DISTINCT d) AS c0",
         "N DECIMAL(18,0)",
         "SELECT COUNT(*) FROM {s}.N_UNIT a JOIN {s}.FEEDS_HEAVY_1_3 x ON x.SRC_ID = a.NODE_ID WHERE a.UID = 12345"),
    case("A08", "The same, as a UNION of fixed-length joins with a filter per hop",
         "MATCH (:Unit {uid: 12345}) (()-[r:FEEDS WHERE r.w >= 2]->()){1,3} (d:Unit) RETURN count(DISTINCT d) AS c0",
         "N DECIMAL(18,0)",
         "SELECT COUNT(*) FROM (SELECT DISTINCT d FROM ("
         "SELECT r1.END_ID d FROM {s}.N_UNIT a JOIN {s}.R_FEEDS r1 ON r1.START_ID = a.NODE_ID WHERE a.UID = 12345 AND r1.W >= 2 UNION ALL "
         "SELECT r2.END_ID FROM {s}.N_UNIT a JOIN {s}.R_FEEDS r1 ON r1.START_ID = a.NODE_ID JOIN {s}.R_FEEDS r2 "
         "ON r2.START_ID = r1.END_ID WHERE a.UID = 12345 AND r1.W >= 2 AND r2.W >= 2 UNION ALL "
         "SELECT r3.END_ID FROM {s}.N_UNIT a JOIN {s}.R_FEEDS r1 ON r1.START_ID = a.NODE_ID JOIN {s}.R_FEEDS r2 "
         "ON r2.START_ID = r1.END_ID JOIN {s}.R_FEEDS r3 ON r3.START_ID = r2.END_ID "
         "WHERE a.UID = 12345 AND r1.W >= 2 AND r2.W >= 2 AND r3.W >= 2))",
         "SQL joins allow repeated relationships, a QPP does not; equal here only if no cycle repeats an edge"),
    case("A09", "Ontology roll-up: assets per effective class",
         "MATCH (a:Asset)-[:HAS_TYPE]->(:Class)-[:SUBCLASS_OF*0..]->(c:Class) WITH DISTINCT a, c "
         "RETURN c.iri AS c0, count(a) AS c1, min(a.key) AS c2", "I VARCHAR(2000), N DECIMAL(18,0), M DECIMAL(19,0)",
         "SELECT k.IRI, COUNT(*), MIN(a.KEY) FROM {s}.N_ASSET a JOIN {s}.EFFECTIVE_TYPE t ON t.ASSET_ID = a.NODE_ID "
         "JOIN {s}.N_CLASS k ON k.NODE_ID = t.CLASS_ID GROUP BY k.IRI"),
    case("A10", "Triangles through one unit (cyclic 3-join on 600k edges)",
         "MATCH (a:Unit {uid: 12345})-[:FEEDS]->(b)-[:FEEDS]->(c)-[:FEEDS]->(a) RETURN count(*) AS c0", "N DECIMAL(18,0)",
         "SELECT COUNT(*) FROM {s}.N_UNIT a JOIN {s}.R_FEEDS r1 ON r1.START_ID = a.NODE_ID JOIN {s}.R_FEEDS r2 "
         "ON r2.START_ID = r1.END_ID JOIN {s}.R_FEEDS r3 ON r3.START_ID = r2.END_ID AND r3.END_ID = a.NODE_ID WHERE a.UID = 12345"),
    case("A11", "Any relationship type, with type(r)",
         "MATCH (:Asset {key: 7})-[r]->() RETURN type(r) AS c0, count(*) AS c1", "T VARCHAR(50), N DECIMAL(18,0)",
         "SELECT 'DEPENDS_ON', COUNT(*) FROM {s}.N_ASSET a JOIN {s}.R_DEPENDS_ON r ON r.START_ID = a.NODE_ID WHERE a.KEY = 7 "
         "UNION ALL SELECT 'HAS_TYPE', COUNT(*) FROM {s}.N_ASSET a JOIN {s}.R_HAS_TYPE r ON r.START_ID = a.NODE_ID WHERE a.KEY = 7 "
         "UNION ALL SELECT 'SUBCLASS_OF', COUNT(*) FROM {s}.N_ASSET a JOIN {s}.R_SUBCLASS_OF r ON r.START_ID = a.NODE_ID WHERE a.KEY = 7",
         "the user must enumerate the types; zero-count branches appear (Cypher omits them)", expect="differs"),
    case("A11b", "Any relationship type, through R_ANY",
         "MATCH (:Asset {key: 7})-[r]->() RETURN type(r) AS c0, count(*) AS c1", "T VARCHAR(50), N DECIMAL(18,0)",
         "SELECT r.TYPE, COUNT(*) FROM {s}.N_ASSET a JOIN {s}.R_ANY r ON r.START_ID = a.NODE_ID WHERE a.KEY = 7 GROUP BY r.TYPE",
         "R_ANY covers every type (P6)", pushed=("type(",)),
    case("A12", "All nodes regardless of label (labels(n), unlabelled nodes)",
         "MATCH (n) WHERE NOT n:Unit AND NOT n:Bulk RETURN labels(n) AS c0, count(*) AS c1", "L VARCHAR(200), N DECIMAL(18,0)",
         "SELECT LABELS, COUNT(*) FROM {s}.N_ANY WHERE LABELS NOT LIKE '%\"Unit\"%' AND LABELS NOT LIKE '%\"Bulk\"%' GROUP BY LABELS",
         "N_ANY covers every node, the unlabelled one too; LABELS is the list as text (P6)", pushed=("labels(",)),
    case("A13", "Variable depth from a parameter (*1..$k), with SQL recursion",
         "MATCH (:Unit {uid: 12345})-[:FEEDS*1..2]->(d:Unit) RETURN count(DISTINCT d) AS c0", "N DECIMAL(18,0)",
         "SELECT COUNT(DISTINCT x.END_ID) FROM (SELECT r.END_ID FROM {s}.R_FEEDS r "
         "START WITH r.START_ID = (SELECT NODE_ID FROM {s}.N_UNIT WHERE UID = 12345) "
         "CONNECT BY NOCYCLE PRIOR r.END_ID = r.START_ID AND LEVEL <= 2) x",
         "depth is a SQL value (LEVEL); recursion runs in Exasol over a full scan of the 600k edges"),
    case("A13b", "Variable depth from a parameter, through a bag pattern table filtered on HOPS",
         "MATCH (:Asset {key: 42})-[:DEPENDS_ON*1..2]->(d) RETURN count(DISTINCT d) AS c0", "N DECIMAL(18,0)",
         "SELECT COUNT(DISTINCT x.DST_ID) FROM {s}.N_ASSET a JOIN {s}.DEPENDS_ON_PATHS x ON x.SRC_ID = a.NODE_ID "
         "WHERE a.KEY = 42 AND x.HOPS <= 2",
         "HOPS <= 2 bounds the pattern's variable-length relationship (*1..2, P6): no path longer than 2 is "
         "enumerated", pushed=("*1..2]",)),
    case("A14", "Weighted shortest path / graph algorithms (Dijkstra, PageRank, communities)",
         "MATCH (a:Unit {uid: 12345}), (b:Unit) WHERE b.uid IN [12346, 99999] "
         "CALL apoc.algo.dijkstra(a, b, 'FEEDS>', 'w') YIELD path, weight RETURN b.uid AS c0, length(path) AS c1, weight AS c2",
         "U DECIMAL(19,0), H DECIMAL(9,0), W DOUBLE",
         "SELECT b.UID, d.HOPS, d.COST FROM {s}.N_UNIT a JOIN {s}.FEEDS_DIJKSTRA d ON d.SRC_ID = a.NODE_ID "
         "JOIN {s}.N_UNIT b ON d.DST_ID = b.NODE_ID WHERE a.UID = 12345 AND b.UID IN (12346, 99999)",
         "a procedure table (P6): PATTERNS declares the CALL body, its inputs and its columns; the joins bind the "
         "inputs, so the procedure runs once per (a, b) pair", pushed=("apoc.algo.dijkstra(",)),
    case("A15", "Return a subgraph (nodes and relationships as structures)",
         "RETURN 1 AS c0", "X DECIMAL(9,0)",
         None, "SQL returns rows of scalars; paths come back only as rendered strings (A06)"),
    case("X01", "Worked example: dependency impact report (many advanced features)", X01_CYPHER,
         "K DECIMAL(19,0), N VARCHAR(2000), I DECIMAL(18,0), D DECIMAL(9,0), H DECIMAL(18,0), S BOOLEAN, E BOOLEAN, "
         "C VARCHAR(2000), T VARCHAR(20)", X01_SQL),
]
