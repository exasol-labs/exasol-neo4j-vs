"""The expressiveness catalogue: 51 questions plus the X01 worked example, each as native Cypher (the
reference, run through NEO4J_SCAN) and as SQL over the virtual schema NEO4J_CAT. Port of the prototype's
expressiveness.py; the cases are in catalogue_cases.py.

    python -I tests/e2e/catalogue.py [ID ...] [--out=results.json]

Passes when every case meets its expectation: "equal" rows, a documented difference ("differs"), or no SQL
form. Needs the fixture graph and the 200k/600k performance graph (tests/e2e/load_graph.sh all).
"""
import pathlib
import re
import sys
import time

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
from catalogue_cases import CASES, WATCH  # noqa: E402
from harness import (WORK, bag, connect, error_message, explain, neo4j_connection, sql_string,  # noqa: E402
                     strategy, virtual_schema, write_json)

VS = "NEO4J_CAT"


def timed(c, sql):
    t = time.time()
    rows = c.execute(sql).fetchall()
    return time.time() - t, rows


def run(c, connection, cases):
    out = []
    for k in cases:
        r = {"id": k["id"], "title": k["title"], "expect": k["expect"]}
        if k["sql"] is None:
            r["status"] = r["expect"] = "no SQL form"
            print(f"{k['id']:5s} {'no SQL form':12s} {k['title']}", flush=True)
            out.append(r)
            continue
        sql = k["sql"].replace("{s}", VS).replace("{w}", WORK)
        native = (f"SELECT NEO4J_VS.NEO4J_SCAN({sql_string(connection)}, {sql_string(k['cypher'])}) "
                  f"EMITS ({k['emits']})")
        try:
            r["t_native"], want = timed(c, native)
        except Exception as e:  # pyexasol errors
            r["status"], r["error"] = "reference error", error_message(e)
            print(f"{k['id']:5s} REFERENCE ERROR {r['error']}", flush=True)
            out.append(r)
            continue
        try:
            r["strategies"] = [strategy(p) for p in explain(c, sql)]
            r["t_sql"], got = timed(c, sql)
            r["t_sql"] = min(r["t_sql"], timed(c, sql)[0])
        except Exception as e:
            r["status"], r["error"] = "SQL error", error_message(e)
            print(f"{k['id']:5s} SQL ERROR    {r['error']}", flush=True)
            out.append(r)
            continue
        same = bag(got, 6) == bag(want, 6)
        r["status"], r["rows"] = ("equal" if same else "differs"), len(got)
        if k["pushed"]:
            pushdowns = explain(c, sql)
            missing = [m for m in k["pushed"] if not any(m in p for p in pushdowns)]
            if missing or r["strategies"] != ["cypher"]:
                r["status"] = f"not pushed ({', '.join(missing) or '+'.join(r['strategies'])})"
        if not same:
            r["native"], r["sql_rows"] = sorted(map(str, bag(want, 6).items()))[:8], sorted(map(str, bag(got, 6).items()))[:8]
        flag = "" if r["status"] == r["expect"] else "(!)"
        print(f"{k['id']:5s} {r['status']:8s}{flag:4s} pushdowns={len(r['strategies'])} {'+'.join(r['strategies']):18s} "
              f"sql={r['t_sql']:.2f}s native={r['t_native']:.2f}s rows={r['rows']}  {k['title']}", flush=True)
        if flag:
            print("      native:", r["native"], "\n      sql:   ", r["sql_rows"], flush=True)
        out.append(r)
    return out


def main():
    want = {a for a in sys.argv[1:] if not a.startswith("--")}
    out_path = next((a.split("=", 1)[1] for a in sys.argv[1:] if a.startswith("--out=")), None)
    c = connect()
    connection = neo4j_connection(c)
    virtual_schema(c, VS, connection)
    c.execute(f"CREATE SCHEMA IF NOT EXISTS {WORK}")
    c.execute(f"CREATE OR REPLACE TABLE {WORK}.WATCHLIST (UID DECIMAL(19,0))")
    c.execute(f"INSERT INTO {WORK}.WATCHLIST VALUES " + ", ".join(f"({u})" for u in WATCH))
    results = run(c, connection, [k for k in CASES if not want or k["id"] in want])
    met = [r for r in results if r["status"] == r["expect"]]
    counts = {s: sum(1 for r in results if r["status"] == s) for s in sorted({r["status"] for r in results})}
    print(f"\ncatalogue: {len(results)} cases, {len(met)} as expected; {counts}")
    if out_path:
        write_json(out_path, results)
    sys.exit(0 if len(met) == len(results) else 1)


if __name__ == "__main__":
    main()
