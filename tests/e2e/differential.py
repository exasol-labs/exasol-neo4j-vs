"""Differential test: the same SQL through the virtual schema (compiled to Cypher) and over snapshots of its
tables (evaluated by Exasol alone). Result multisets must be equal.

    python -I tests/e2e/differential.py seeded            # the 580 captured prototype queries (every PR)
    python -I tests/e2e/differential.py random N SEED     # N generated queries (nightly: 2,000, fresh seed)
    ... [--out results.json]

The snapshot of each table is `SELECT *` from the virtual schema: a single-table scan, the simplest
translation there is, so every join, filter, aggregate and ordering is checked against Exasol's own
evaluation. The schema under test is NEO4J_DIFF; snapshots live in NEO4J_E2E_WORK. Port of the prototype's
diff.py; the generator adds pattern-table join shapes (pattern tables with outer joins, outer joins after a
pattern, joins continuing from a pattern), the shapes of fixed compiler bugs, and scalar functions.
"""
import json
import pathlib
import random
import re
import sys
from collections import Counter

import pyexasol

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
from harness import (
    ROOT,
    WORK,
    bag,
    connect,
    error_message,
    explain,
    neo4j_connection,
    strategy,
    tables,
    virtual_schema,
    write_json,
)

VS = "NEO4J_DIFF"
# The fixture graph's tables; the 200k/600k performance tables are not snapshotted.
SNAPSHOT = ["N_ASSET", "N_CLASS", "N_CRITICAL", "N_SUPPLIER", "R_DEPENDS_ON", "R_HAS_TYPE", "R_SUBCLASS_OF",
            "EFFECTIVE_TYPE", "DEPENDS_ON_REACH", "DEPENDS_ON_UNDIRECTED", "DEPENDS_ON_PATHS",
            "DEPENDS_ON_SHORTEST", "TYPE_WITNESS", "L_ASSET_TAGS"]
SEEDED = ["diff_seed42", "diff_seed7"]

# ----------------------------------------------------------------------------------------- generator
STR_VALUES = ["'Pump 7'", "'Valve 9'", "'pump 41'", "''", "'Component 17'", "'zzz'", "NULL"]
NUM_VALUES = ["7", "9", "11", "17", "40", "0", "-1", "NULL"]
LIKES = ["'Pump%'", "'%7'", "'_ump%'", "'%\\_%'", "'%'", "'Fan\\_\\%42'"]


def pred(alias, rnd, depth=0):
    kind = rnd.choice(["s", "s", "n", "n", "null", "like", "in", "between", "score"]
                      + (["and", "or", "not"] if depth < 2 else []))
    if kind == "and":
        return f"({pred(alias, rnd, depth + 1)} AND {pred(alias, rnd, depth + 1)})"
    if kind == "or":
        return f"({pred(alias, rnd, depth + 1)} OR {pred(alias, rnd, depth + 1)})"
    if kind == "not":
        return f"(NOT {pred(alias, rnd, depth + 1)})"
    if kind == "s":
        return f"{alias}.NAME {rnd.choice(['=', '<>', '<', '<=', '>', '>='])} {rnd.choice(STR_VALUES)}"
    if kind == "n":
        return f"{alias}.KEY {rnd.choice(['=', '<>', '<', '<=', '>', '>='])} {rnd.choice(NUM_VALUES)}"
    if kind == "score":
        return f"{alias}.SCORE {rnd.choice(['=', '<>', '<', '>'])} {rnd.choice(['1.5', '0', '-2.0', 'NULL'])}"
    if kind == "null":
        return f"{alias}.{rnd.choice(['NAME', 'KEY', 'SCORE', 'SERIAL'])} IS {rnd.choice(['', 'NOT '])}NULL"
    if kind == "like":
        p = rnd.choice(LIKES)
        return f"{alias}.NAME LIKE {p}" + (" ESCAPE '\\'" if "\\" in p else "")
    if kind == "in":
        return f"{alias}.KEY IN ({', '.join(rnd.sample(NUM_VALUES, 3))})"
    return f"{alias}.KEY BETWEEN {rnd.choice(NUM_VALUES)} AND {rnd.choice(NUM_VALUES)}"


def rel_pred(alias, rnd):
    return rnd.choice([f"{alias}.CRITICALITY = 'HIGH'", f"{alias}.CRITICALITY IS NULL",
                       f"{alias}.CRITICALITY <> 'LOW'", f"{alias}.DEP_KEY IN ('d1', 'd4', 'd7')"])


def prototype_shape(rnd):
    """The prototype generator's 13 shapes, unchanged."""
    shape = rnd.choice(["scan", "hop1", "hop2", "selfjoin", "agg", "left", "reach", "ontology", "topn", "witness",
                        "avg", "outer", "escape"])
    if shape == "avg":
        return (f"SELECT b.KEY AS G, AVG(a.KEY) AS V, COUNT(*) AS N FROM {{s}}.N_ASSET a JOIN {{s}}.R_DEPENDS_ON r "
                f"ON r.START_ID = a.NODE_ID JOIN {{s}}.N_ASSET b ON b.NODE_ID = r.END_ID WHERE {pred('a', rnd)} "
                f"GROUP BY b.KEY")
    if shape == "outer":
        j = rnd.choice(["RIGHT", "FULL"])
        return (f"SELECT a.KEY, r.DEP_KEY FROM {{s}}.N_ASSET a {j} OUTER JOIN {{s}}.R_DEPENDS_ON r "
                f"ON r.START_ID = a.NODE_ID AND {pred('a', rnd)}")
    if shape == "escape":
        return (f"SELECT a.KEY, r.DEP_KEY FROM {{s}}.N_ASSET a JOIN {{s}}.R_DEPENDS_ON r ON r.START_ID = a.NODE_ID "
                f"WHERE a.NAME LIKE 'Fan\\_%' ESCAPE '\\' OR {pred('a', rnd)}")
    if shape == "scan":
        return f"SELECT a.KEY, a.NAME, a.SCORE FROM {{s}}.N_ASSET a WHERE {pred('a', rnd)}"
    if shape == "hop1":
        return (f"SELECT a.NAME AS A, r.DEP_KEY, r.CRITICALITY, b.KEY AS B FROM {{s}}.N_ASSET a "
                f"JOIN {{s}}.R_DEPENDS_ON r ON r.START_ID = a.NODE_ID JOIN {{s}}.N_ASSET b ON b.NODE_ID = r.END_ID "
                f"WHERE {pred('a', rnd)} OR {pred('b', rnd)}")
    if shape == "hop2":
        return (f"SELECT a.KEY AS A, c.KEY AS C FROM {{s}}.N_ASSET a JOIN {{s}}.R_DEPENDS_ON r1 ON r1.START_ID = a.NODE_ID "
                f"JOIN {{s}}.R_DEPENDS_ON r2 ON r2.START_ID = r1.END_ID JOIN {{s}}.N_ASSET c ON c.NODE_ID = r2.END_ID "
                f"WHERE {pred('c', rnd)}")
    if shape == "selfjoin":
        return (f"SELECT r1.DEP_KEY AS X, r2.DEP_KEY AS Y FROM {{s}}.R_DEPENDS_ON r1 JOIN {{s}}.R_DEPENDS_ON r2 "
                f"ON r2.START_ID = r1.END_ID "
                f"{rnd.choice(['', 'AND r1.CRITICALITY = r2.CRITICALITY', 'AND r1.REL_ID = r2.REL_ID'])}")
    if shape == "agg":
        g = rnd.choice(["r.CRITICALITY", "a.NAME", "b.KEY"])
        agg = rnd.choice(["COUNT(*)", "COUNT(a.SCORE)", "COUNT(DISTINCT a.NAME)", "SUM(a.KEY)", "MIN(a.NAME)",
                          "MAX(b.KEY)"])
        bound = "'A'" if agg in ("MIN(a.NAME)",) else "1"  # the prototype compared text with 1 here
        having = rnd.choice(["", f" HAVING {agg} > {bound}", " HAVING COUNT(*) >= 1"])
        where = rnd.choice(["", f" WHERE {pred('a', rnd)}"])
        joins = (f"FROM {{s}}.N_ASSET a JOIN {{s}}.R_DEPENDS_ON r ON r.START_ID = a.NODE_ID "
                 f"JOIN {{s}}.N_ASSET b ON b.NODE_ID = r.END_ID{where}")
        if rnd.random() < 0.3:
            return f"SELECT {agg} AS V, COUNT(*) AS N {joins}"
        return f"SELECT {g} AS G, {agg} AS V {joins} GROUP BY {g}{having}"
    if shape == "left":
        on = rnd.choice(["", " AND r.CRITICALITY = 'HIGH'", " AND r.CRITICALITY IS NULL", f" AND {pred('a', rnd)}"])
        return (f"SELECT a.KEY, r.DEP_KEY FROM {{s}}.N_ASSET a LEFT JOIN {{s}}.R_DEPENDS_ON r "
                f"ON r.START_ID = a.NODE_ID{on}"
                + rnd.choice(["", " WHERE r.DEP_KEY IS NULL", f" WHERE {pred('a', rnd)}"]))
    if shape == "reach":
        return (f"SELECT s.KEY AS S, d.KEY AS D FROM {{s}}.N_ASSET s JOIN {{s}}.DEPENDS_ON_REACH x "
                f"ON x.SRC_ID = s.NODE_ID JOIN {{s}}.N_ASSET d ON d.NODE_ID = x.DST_ID WHERE {pred('d', rnd)}")
    if shape == "ontology":
        return (f"SELECT a.KEY, k.IRI FROM {{s}}.N_ASSET a JOIN {{s}}.EFFECTIVE_TYPE t ON t.ASSET_ID = a.NODE_ID "
                f"JOIN {{s}}.N_CLASS k ON k.NODE_ID = t.CLASS_ID WHERE {pred('a', rnd)}"
                + rnd.choice(["", " AND k.IRI = 'Equipment'"]))
    if shape == "witness":
        return (f"SELECT a.KEY, w.HOPS, w.WITNESS FROM {{s}}.TYPE_WITNESS w JOIN {{s}}.N_ASSET a "
                f"ON a.NODE_ID = w.ASSET_ID WHERE {pred('a', rnd)}")
    o = rnd.choice(["a.NAME", "a.KEY DESC", "a.SCORE", "a.NAME DESC NULLS LAST", "a.SCORE NULLS FIRST"])
    return f"SELECT a.NAME, a.KEY, a.SCORE FROM {{s}}.N_ASSET a ORDER BY {o}, a.KEY LIMIT {rnd.randint(1, 5)}"


def join_shape(rnd):
    """Pattern tables, outer joins and joins after a pattern, combined, and the shapes of two fixed compiler bugs."""
    shape = rnd.choice(["pattern_left", "left_after_pattern", "join_after_pattern", "left_node_on_bound",
                        "bushy", "pattern_agg", "undirected", "paths_left", "right_after_pattern"])
    if shape == "pattern_left":  # a node table LEFT JOINed to a pattern, then to the far node
        return ("SELECT a.KEY AS A, d.KEY AS D FROM {s}.N_ASSET a LEFT JOIN {s}.DEPENDS_ON_REACH x "
                "ON x.SRC_ID = a.NODE_ID LEFT JOIN {s}.N_ASSET d ON d.NODE_ID = x.DST_ID"
                + rnd.choice(["", f" WHERE {pred('a', rnd)}", f" WHERE {pred('d', rnd)}"]))
    if shape == "left_after_pattern":  # outer join after a pattern table
        return (f"SELECT s.KEY AS S, r.DEP_KEY FROM {{s}}.DEPENDS_ON_REACH x JOIN {{s}}.N_ASSET s "
                f"ON s.NODE_ID = x.SRC_ID LEFT JOIN {{s}}.R_DEPENDS_ON r ON r.START_ID = x.DST_ID AND {rel_pred('r', rnd)}"
                + rnd.choice(["", f" WHERE {pred('s', rnd)}", " WHERE r.REL_ID IS NULL"]))
    if shape == "join_after_pattern":  # a pattern table, then a relationship and node joined to its far end
        return (f"SELECT a.KEY, k.IRI, k2.IRI AS SUPER FROM {{s}}.EFFECTIVE_TYPE t JOIN {{s}}.N_ASSET a "
                f"ON a.NODE_ID = t.ASSET_ID JOIN {{s}}.N_CLASS k ON k.NODE_ID = t.CLASS_ID "
                f"{rnd.choice(['', 'LEFT '])}JOIN {{s}}.R_SUBCLASS_OF sc ON sc.START_ID = k.NODE_ID "
                f"{rnd.choice(['', 'LEFT '])}JOIN {{s}}.N_CLASS k2 ON k2.NODE_ID = sc.END_ID WHERE {pred('a', rnd)}")
    if shape == "left_node_on_bound":  # fixed bug: LEFT JOIN of a node table on an ID bound earlier
        t = rnd.choice(["N_SUPPLIER", "N_CRITICAL", "N_ASSET"])
        col = "NAME"
        return (f"SELECT r.DEP_KEY, b.{col} AS B FROM {{s}}.R_DEPENDS_ON r LEFT JOIN {{s}}.{t} b "
                f"ON b.NODE_ID = r.{rnd.choice(['END_ID', 'START_ID'])}"
                + rnd.choice(["", f" WHERE {rel_pred('r', rnd)}", " WHERE b.NODE_ID IS NULL"]))
    if shape == "bushy":  # fixed bug: a join whose right side is itself a join
        return (f"SELECT a.KEY AS A, b.KEY AS B FROM {{s}}.N_ASSET a JOIN ({{s}}.R_DEPENDS_ON r JOIN {{s}}.N_ASSET b "
                f"ON b.NODE_ID = r.END_ID AND {pred('b', rnd)}) ON r.START_ID = a.NODE_ID"
                + rnd.choice(["", f" WHERE {pred('a', rnd)}"]))
    if shape == "pattern_agg":
        return (f"SELECT d.KEY, COUNT(DISTINCT s.KEY) AS N, COUNT(*) AS M FROM {{s}}.N_ASSET d "
                f"{rnd.choice(['', 'LEFT '])}JOIN {{s}}.DEPENDS_ON_REACH x ON x.DST_ID = d.NODE_ID "
                f"LEFT JOIN {{s}}.N_ASSET s ON s.NODE_ID = x.SRC_ID GROUP BY d.KEY"
                + rnd.choice(["", " HAVING COUNT(*) > 1"]))
    if shape == "undirected":
        return (f"SELECT a.KEY AS A, b.NAME AS B FROM {{s}}.N_ASSET a JOIN {{s}}.DEPENDS_ON_UNDIRECTED u "
                f"ON u.A_ID = a.NODE_ID {rnd.choice(['', 'LEFT '])}JOIN {{s}}.N_ASSET b ON b.NODE_ID = u.B_ID "
                f"WHERE {pred('a', rnd)}")
    if shape == "paths_left":  # a bag pattern table with expression columns, outer-joined
        return (f"SELECT a.KEY, p.HOPS FROM {{s}}.N_ASSET a LEFT JOIN {{s}}.DEPENDS_ON_PATHS p "
                f"ON p.SRC_ID = a.NODE_ID AND p.HOPS {rnd.choice(['<= 1', '>= 2', '= 3'])}"
                + rnd.choice(["", f" WHERE {pred('a', rnd)}"]))
    return (f"SELECT a.KEY, x.DST_ID IS NULL AS NO_DST FROM {{s}}.DEPENDS_ON_REACH x "
            f"{rnd.choice(['RIGHT', 'FULL'])} OUTER JOIN {{s}}.N_ASSET a ON a.NODE_ID = x.SRC_ID AND {pred('a', rnd)}")


# P6: scalar functions, CASE, AVG and expressions over aggregates; text with '' and NULL as group keys.
TEXT_FNS = ["LOWER(a.NAME)", "UPPER(a.NAME)", "SUBSTR(a.NAME, 1, 4)", "SUBSTR(a.NAME, 0, 2)", "SUBSTR(a.NAME, 6)",
            "SUBSTR(a.NAME, 2, 0)", "a.NAME || '-' || r.CRITICALITY", "CONCAT(a.NAME, NULL, '!')",
            "COALESCE(r.CRITICALITY, 'none')", "NVL(a.NAME, '')",
            "CASE WHEN a.SCORE > 0 THEN 'pos' WHEN a.SCORE <= 0 THEN 'non-pos' ELSE 'unknown' END",
            "CASE a.KEY WHEN 7 THEN 'seven' WHEN 9 THEN 'nine' END", "CASE r.CRITICALITY WHEN 'HIGH' THEN '' ELSE 'x' END"]
NUM_FNS = ["a.KEY + 1", "a.KEY * 2 - 3", "-a.KEY", "10 - a.KEY", "a.SCORE / 2.0", "a.SCORE * 2", "a.KEY / 2",
           "a.KEY + a.SCORE", "CASE WHEN a.KEY > 10 THEN a.KEY ELSE -1 END"]


def function_shape(rnd):
    """Scalar functions everywhere Exasol pushes them: select list, filter, group key, over aggregates."""
    joins = f"FROM {{s}}.N_ASSET a {rnd.choice(['', 'LEFT '])}JOIN {{s}}.R_DEPENDS_ON r ON r.START_ID = a.NODE_ID"
    t, n = rnd.choice(TEXT_FNS), rnd.choice(NUM_FNS)
    where = rnd.choice(["", f" WHERE {pred('a', rnd)}", f" WHERE {t} = 'pump 7'", f" WHERE {n} > 8",
                        f" WHERE {t} LIKE 'p%'", " WHERE a.NAME LIKE 'Fan!_%' ESCAPE '!'",
                        f" WHERE {t} IS NULL", f" WHERE {n} BETWEEN 0 AND 20"])
    shape = rnd.choice(["select", "select", "group_fn", "group_text", "aggs", "list"])
    if shape == "list":  # a list table: one row per element
        return (f"SELECT a.KEY, t.POS, t.ITEM FROM {{s}}.N_ASSET a {rnd.choice(['', 'LEFT '])}JOIN {{s}}.L_ASSET_TAGS t "
                f"ON t.NODE_ID = a.NODE_ID WHERE {rnd.choice([pred('a', rnd), 't.POS = 1', 't.ITEM = ' + chr(39) + 'a' + chr(39)])}"
                + rnd.choice(["", " AND t.POS > 1"]))
    if shape == "select":
        return f"SELECT a.KEY, {t} AS T, {n} AS N {joins}{where}"
    if shape == "group_fn":
        return f"SELECT {t} AS G, COUNT(*) AS C, SUM(a.KEY) AS S {joins}{where} GROUP BY {t}"
    if shape == "group_text":  # two-phase grouping: '' and NULL names fall in one group
        g = rnd.choice(["a.NAME", "r.CRITICALITY", "a.SCORE"])
        agg = rnd.choice(["AVG(a.KEY)", "AVG(a.SCORE)", "SUM(a.KEY)", "MIN(a.SCORE)", "MAX(a.NAME)", "COUNT(r.DEP_KEY)",
                          "COUNT(DISTINCT a.KEY)", "AVG(DISTINCT a.KEY)"])
        having = rnd.choice(["", f" HAVING {agg} IS NOT NULL", " HAVING COUNT(*) > 1"])
        return f"SELECT {g} AS G, {agg} AS V, COUNT(*) AS C {joins}{where} GROUP BY {g}{having}"
    over = rnd.choice(["COUNT(*) + 1", "CASE WHEN COUNT(*) > 2 THEN 'many' ELSE 'few' END", "AVG(a.KEY) * 2",
                       "SUM(a.KEY) - MIN(a.KEY)"])
    having = rnd.choice(["", " HAVING MAX(a.KEY) BETWEEN 1 AND 50", " HAVING AVG(a.KEY) > 10"])
    return f"SELECT a.KEY > 10 AS BIG, {over} AS V, AVG(a.KEY) AS A {joins}{where} GROUP BY a.KEY > 10{having}"


FIXED = [
    "SELECT SUM(a.KEY) AS S, COUNT(*) AS N, MIN(a.NAME) AS M FROM {s}.N_ASSET a WHERE a.KEY > 1000",
    "SELECT COUNT(a.NAME), COUNT(DISTINCT a.NAME), COUNT(a.SCORE) FROM {s}.N_ASSET a",
    "SELECT a.KEY FROM {s}.N_ASSET a WHERE a.NAME <> 'Valve 9'",
    "SELECT a.KEY FROM {s}.N_ASSET a WHERE a.SCORE IS NULL",
    "SELECT r.DEP_KEY FROM {s}.R_DEPENDS_ON r WHERE r.CRITICALITY IS NULL",
    "SELECT r.DEP_KEY, s.NAME FROM {s}.R_DEPENDS_ON r JOIN {s}.N_SUPPLIER s ON s.NODE_ID = r.END_ID",
    "SELECT COUNT(*) FROM {s}.R_DEPENDS_ON r1 JOIN {s}.R_DEPENDS_ON r2 ON r2.START_ID = r1.END_ID",
    "SELECT r1.DEP_KEY, r2.DEP_KEY AS D2 FROM {s}.R_DEPENDS_ON r1 JOIN {s}.R_DEPENDS_ON r2 ON r2.REL_ID = r1.REL_ID",
    "SELECT a.KEY, b.KEY AS K2 FROM {s}.N_ASSET a JOIN {s}.N_ASSET b ON a.NAME = b.NAME",
    "SELECT s.KEY AS S, d.KEY AS D FROM {s}.N_ASSET s JOIN {s}.DEPENDS_ON_REACH x ON x.SRC_ID = s.NODE_ID "
    "JOIN {s}.N_ASSET d ON d.NODE_ID = x.DST_ID",
    "SELECT COUNT(*) FROM {s}.DEPENDS_ON_REACH x WHERE x.SRC_ID = x.DST_ID",
    "SELECT a.KEY, r.DEP_KEY FROM {s}.N_ASSET a LEFT JOIN {s}.R_DEPENDS_ON r ON r.START_ID = a.NODE_ID "
    "AND r.CRITICALITY = 'HIGH'",
    "SELECT a.NAME FROM {s}.N_ASSET a WHERE a.NAME LIKE 'Fan\\_\\%%' ESCAPE '\\'",
    "SELECT a.NAME, a.KEY FROM {s}.N_ASSET a ORDER BY a.NAME NULLS FIRST, a.KEY LIMIT 3",
    "SELECT a.NAME, a.KEY FROM {s}.N_ASSET a ORDER BY a.SCORE DESC, a.KEY LIMIT 3 OFFSET 1",
]


def generated(n, seed):
    """FIXED, then n queries: half from the prototype's shapes, a quarter each from the join and the function shapes."""
    rnd = random.Random(seed)
    out = [(f"fixed-{i}", q) for i, q in enumerate(FIXED)]
    for i in range(n):
        x = rnd.random()
        q = join_shape(rnd) if x < 0.25 else function_shape(rnd) if x < 0.5 else prototype_shape(rnd)
        out.append((f"s{seed}-{i:04d}", q))
    return out


def seeded():
    """The prototype's captured differential queries, with its schema placeholder `VS.` as `{s}.`."""
    out = []
    for name in SEEDED:
        path = ROOT / f"crates/neo4j-vs-core/tests/fixtures/prototype/{name}.jsonl"
        for line in path.read_text().splitlines():
            r = json.loads(line)
            out.append((r["id"], re.sub(r"\bVS\.", "{s}.", r["sql"])))
    return out


# ----------------------------------------------------------------------------------------- runner
def snapshot(c):
    c.execute(f"CREATE SCHEMA IF NOT EXISTS {WORK}")
    present = set(tables(c, VS))
    for t in SNAPSHOT:
        if t in present:
            c.execute(f"CREATE OR REPLACE TABLE {WORK}.{t} AS SELECT * FROM {VS}.{t}")


def run(c, queries):
    results, mix = [], Counter()
    for qid, q in queries:
        sql, ref = q.replace("{s}", VS), q.replace("{s}", WORK)
        r = {"id": qid, "sql": sql}
        try:
            r["strategies"] = [strategy(p) for p in explain(c, sql)]
            got, want = bag(c.execute(sql).fetchall()), bag(c.execute(ref).fetchall())
        except pyexasol.ExaError as e:
            r["status"], r["error"] = "error", error_message(e)
            print(f"ERROR    {qid}: {sql}\n         {r['error']}", flush=True)
            results.append(r)
            continue
        mix.update(r["strategies"])
        r["status"] = "equal" if got == want else "mismatch"
        if got != want:
            r["neo4j"], r["exasol"] = sorted(map(str, got.items())), sorted(map(str, want.items()))
            print(f"MISMATCH {qid}: {sql}\n   neo4j:  {r['neo4j'][:10]}\n   exasol: {r['exasol'][:10]}", flush=True)
        results.append(r)
    return results, mix


def main():
    args = [a for a in sys.argv[1:] if not a.startswith("--")]
    out = next((a.split("=", 1)[1] for a in sys.argv[1:] if a.startswith("--out=")), None)
    mode = args[0] if args else "seeded"
    if mode == "seeded":
        queries = seeded()
    elif mode == "random":
        queries = generated(int(args[1]) if len(args) > 1 else 200, int(args[2]) if len(args) > 2 else 42)
    else:
        sys.exit(f"unknown mode {mode}: seeded | random N SEED")
    c = connect()
    virtual_schema(c, VS, neo4j_connection(c))
    snapshot(c)
    results, mix = run(c, queries)
    status = Counter(r["status"] for r in results)
    print(f"\ndifferential {mode}: {len(results)} queries, {status['equal']} equal, {status['mismatch']} mismatches, "
          f"{status['error']} errors; pushdowns by strategy: {dict(sorted(mix.items()))}")
    if out:
        write_json(out, {"mode": mode, "args": args, "status": dict(status), "strategies": dict(mix),
                         "results": results})
    sys.exit(0 if status["equal"] == len(results) else 1)


if __name__ == "__main__":
    main()
