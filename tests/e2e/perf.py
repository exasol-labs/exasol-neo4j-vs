"""Performance: smoke budgets (every PR) and the full 200k/600k run with a trend file (nightly).

    python -I tests/e2e/perf.py smoke                 # budgets; exit 1 when one is exceeded
    python -I tests/e2e/perf.py full [--trend=FILE]   # smoke, plus the query table; appends one JSON line

Needs the performance graph (tests/e2e/load_graph.sh <container> all). Budgets are the performance targets
(docs/development.md, End-to-end suites) with 50 % headroom for shared runners. Each figure is the best of several runs, query cache off.
Port of the prototype's perf_rust.py.
"""
import json
import pathlib
import sys
import time
from concurrent.futures import ThreadPoolExecutor
from datetime import UTC, datetime

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
from harness import connect, neo4j_connection, sql_string, virtual_schema

VS, VS_SCAN = "NEO4J_PERF", "NEO4J_PERF_SCAN"
HEADROOM = 1.5
# Plan §1: (target, "max" or "min").
TARGETS = {
    "selective query, end to end (s)": (0.08, "max"),
    "scan UDF floor, RETURN 1 (s)": (0.05, "max"),
    "8 concurrent selective queries, wall (s)": (0.35, "max"),
    "streaming into Exasol (M rows/s)": (0.5, "min"),
    "pattern table joined at both ends (s)": (0.15, "max"),
}
SELECTIVE = "SELECT a.NAME FROM {s}.N_UNIT a WHERE a.UID = 12345"
# Streaming: 600k rows of 3 ids out of the scan UDF, counted by Exasol (through the virtual schema, Exasol
# would push the COUNT into Cypher and stream one row).
STREAM = ("SELECT COUNT(*), COUNT(DISTINCT C1) FROM (SELECT NEO4J_VS.NEO4J_SCAN({c}, 'MATCH (s)-[r:FEEDS]->(e) "
          "RETURN elementId(r) AS c0, elementId(s) AS c1, elementId(e) AS c2') "
          "EMITS (C0 VARCHAR(100), C1 VARCHAR(100), C2 VARCHAR(100)))")
STREAM_ROWS = 600_000
# P7 regression: with both ends joined to N_UNIT, the unfiltered end must be bound by the pattern, not matched
# over all 200k units first (1.43 s before the fix). Same answer as the pattern joined at the start only.
BOTH_ENDS = ("SELECT COUNT(DISTINCT b.UID) FROM {s}.N_UNIT a JOIN {s}.FEEDS_REACH3 x ON x.SRC_ID = a.NODE_ID "
             "JOIN {s}.N_UNIT b ON b.NODE_ID = x.DST_ID WHERE a.UID = 12345")
ONE_END = ("SELECT COUNT(DISTINCT x.DST_ID) FROM {s}.N_UNIT a JOIN {s}.FEEDS_REACH3 x ON x.SRC_ID = a.NODE_ID "
           "WHERE a.UID = 12345")

QUERIES = {
    "point lookup (1 unit by uid)": SELECTIVE,
    "2-hop from one unit": "SELECT c.UID FROM {s}.N_UNIT a JOIN {s}.R_FEEDS r1 ON r1.START_ID = a.NODE_ID "
                           "JOIN {s}.R_FEEDS r2 ON r2.START_ID = r1.END_ID JOIN {s}.N_UNIT c ON c.NODE_ID = r2.END_ID "
                           "WHERE a.UID = 12345",
    "reachable <=3 hops, both ends joined (pattern table)": BOTH_ENDS,
    "reachable <=3 hops (pattern table)": "SELECT COUNT(*) FROM {s}.N_UNIT a JOIN {s}.FEEDS_REACH3 x "
                                          "ON x.SRC_ID = a.NODE_ID WHERE a.UID = 12345",
    "edges per plant (aggregate)": "SELECT a.PLANT, COUNT(*) FROM {s}.N_UNIT a JOIN {s}.R_FEEDS r "
                                   "ON r.START_ID = a.NODE_ID GROUP BY a.PLANT",
    "top-10 in-degree": "SELECT a.UID, COUNT(*) AS N FROM {s}.N_UNIT a JOIN {s}.R_FEEDS r ON r.END_ID = a.NODE_ID "
                        "GROUP BY a.UID ORDER BY N DESC, a.UID LIMIT 10",
    "bulk: 200k units, 3 cols": "SELECT COUNT(*), COUNT(DISTINCT PLANT) FROM (SELECT UID, NAME, PLANT "
                                "FROM {s}.N_UNIT WHERE UID >= 0)",
    "bulk: 600k edges, 3 ids": "SELECT COUNT(*), COUNT(DISTINCT START_ID) FROM (SELECT REL_ID, START_ID, END_ID "
                               "FROM {s}.R_FEEDS WHERE REL_ID IS NOT NULL)",
}


def best(c, sql, runs):
    times, rows = [], None
    for _ in range(runs):
        t = time.time()
        rows = c.execute(sql).fetchall()
        times.append(time.time() - t)
    return min(times), rows


def concurrent(n, sql):
    conns = [connect() for _ in range(n)]

    def one(conn):
        t = time.time()
        conn.execute(sql).fetchall()
        return time.time() - t

    walls = []
    for _ in range(3):
        t0 = time.time()
        with ThreadPoolExecutor(n) as ex:
            list(ex.map(one, conns))
        walls.append(time.time() - t0)
    for x in conns:
        x.close()
    return min(walls)


def smoke(c, connection):
    m = {}
    best(c, SELECTIVE.format(s=VS), 2)  # warm the adapter and the scan's library
    m["selective query, end to end (s)"] = best(c, SELECTIVE.format(s=VS), 5)[0]
    floor = f"SELECT NEO4J_VS.NEO4J_SCAN({sql_string(connection)}, 'RETURN 1 AS c0') EMITS (C0 DECIMAL(18,0))"
    m["scan UDF floor, RETURN 1 (s)"] = best(c, floor, 5)[0]
    m["8 concurrent selective queries, wall (s)"] = concurrent(8, SELECTIVE.format(s=VS))
    t, rows = best(c, STREAM.format(c=sql_string(connection)), 3)
    assert rows[0][0] == STREAM_ROWS, rows
    m["streaming into Exasol (M rows/s)"] = STREAM_ROWS / t / 1e6
    t, rows = best(c, BOTH_ENDS.format(s=VS), 3)
    assert rows == c.execute(ONE_END.format(s=VS)).fetchall(), rows
    m["pattern table joined at both ends (s)"] = t
    m["adapter only, EXPLAIN VIRTUAL (s)"] = best(c, "EXPLAIN VIRTUAL " + SELECTIVE.format(s=VS), 5)[0]
    failed = []
    print(f"{'metric':45s} {'measured':>9s} {'target':>8s} {'budget':>8s}")
    for name, value in m.items():
        if name not in TARGETS:
            print(f"{name:45s} {value:9.3f}")
            continue
        target, kind = TARGETS[name]
        budget = target * HEADROOM if kind == "max" else target / HEADROOM
        ok = value <= budget if kind == "max" else value >= budget
        print(f"{name:45s} {value:9.3f} {target:8.3f} {budget:8.3f}  {'ok' if ok else 'OVER BUDGET'}")
        if not ok:
            failed.append(name)
    return m, failed


def full(c):
    print(f"\n{'query':40s} {'full':>8s} {'scan-only':>10s}  same")
    out = {}
    for name, q in QUERIES.items():
        t_full, r_full = best(c, q.format(s=VS), 3)
        if "pattern" in name:  # pattern tables have no scan-only form worth timing
            t_scan, same = None, True
        else:
            t_scan, r_scan = best(c, q.format(s=VS_SCAN), 3)
            same = sorted(r_full) == sorted(r_scan)
        out[name] = {"full": t_full, "scan_only": t_scan, "same": same}
        scan = f"{t_scan:9.2f}s" if t_scan is not None else f"{'—':>10s}"
        print(f"{name:40s} {t_full:7.2f}s {scan}  {same}")
    return out


def main():
    mode = next((a for a in sys.argv[1:] if not a.startswith("--")), "smoke")
    trend = next((a.split("=", 1)[1] for a in sys.argv[1:] if a.startswith("--trend=")), None)
    c = connect()
    connection = neo4j_connection(c)
    virtual_schema(c, VS, connection)
    metrics, failed = smoke(c, connection)
    record = {"at": datetime.now(UTC).isoformat(timespec="seconds"), "smoke": metrics}
    if mode == "full":
        virtual_schema(c, VS_SCAN, connection, JOIN_PUSHDOWN="OFF")
        record["queries"] = full(c)
        failed += [f"{n}: full and scan-only differ" for n, q in record["queries"].items() if not q["same"]]
    if trend:
        with open(trend, "a") as f:
            f.write(json.dumps(record) + "\n")
    if failed:
        sys.exit("perf: " + "; ".join(failed))
    print("perf: PASS")


if __name__ == "__main__":
    main()
