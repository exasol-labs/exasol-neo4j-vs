"""Runs the ESV example against the starter kit's local Exasol: sources, model, query, then (with --drop) removal.

    python -I examples/esv/run.py            # steps 1-3, leaves the model in place
    python -I examples/esv/run.py --drop     # steps 1-3, then 99_drop.sql
    python -I examples/esv/run.py --only-drop

Needs the Neo4j virtual schema NEO4J_CAT (tests/e2e: make e2e-catalogue). Reads the password from the kit's
credentials file; never prints it. Stops at the first statement whose result reports STATUS = 'ERROR'.
"""
import pathlib
import sys

HERE = pathlib.Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent.parent / "tests" / "e2e"))
from harness import connect  # noqa: E402

# Every fact and dimension expression, run against its source with the entity's alias before it is registered.
SMOKE = [
    "SELECT wo.ORDER_ID, wo.COST_EUR, DATE_TRUNC('MONTH', wo.ORDER_DATE) FROM NEO4J_DEMO_SRC.WORK_ORDERS wo LIMIT 1",
    "SELECT ag.ASSET_KEY, ag.ASSET_NAME, ag.DEPENDENCY_COUNT FROM NEO4J_DEMO_SRC.ASSET_GRAPH ag LIMIT 1",
    "SELECT COUNT(*) - COUNT(DISTINCT ASSET_KEY) FROM NEO4J_DEMO_SRC.ASSET_GRAPH",  # 0: the key is unique
    "SELECT COUNT(*) FROM NEO4J_DEMO_SRC.WORK_ORDERS wo LEFT JOIN NEO4J_DEMO_SRC.ASSET_GRAPH ag "
    "ON wo.ASSET_KEY = ag.ASSET_KEY WHERE ag.ASSET_KEY IS NULL",  # 0: every order finds its asset
]


def statements(path):
    """Splits a script at lines ending in ';' outside quotes."""
    text, out, buf, quoted = path.read_text(), [], [], False
    for line in text.splitlines():
        if not buf and (not line.strip() or line.lstrip().startswith("--")):
            continue
        buf.append(line)
        quoted ^= line.count("'") % 2 == 1
        if not quoted and line.rstrip().endswith(";"):
            out.append("\n".join(buf).rstrip().rstrip(";"))
            buf = []
    return out


def run(c, name):
    for sql in statements(HERE / name):
        st = c.execute(sql)
        rows = st.fetchall() if st.result_type == "resultSet" else []
        cols = [x.upper() for x in st.columns()] if rows else []
        head = " ".join(sql.split())[:90]
        if "STATUS" in cols:
            status = [r[cols.index("STATUS")] for r in rows]
            print(f"  {head} -> {status}")
            if "ERROR" in status:
                sys.exit(f"stopped: {rows}")
        elif rows and name == "03_query.sql":
            print("  " + " | ".join(cols))
            for r in rows:
                print("  " + " | ".join(str(v) for v in r))
        else:
            print(f"  {head}")


def main():
    c = connect()
    if "--only-drop" not in sys.argv:
        print("01_source.sql")
        run(c, "01_source.sql")
        print("smoke tests")
        for sql in SMOKE:
            print(f"  {sql[:90]} -> {c.execute(sql).fetchall()}")
        print("02_model.sql")
        run(c, "02_model.sql")
        issues = c.execute("SELECT SEVERITY, RULE_CODE, OBJECT_NAME, MESSAGE FROM "
                           "SEMANTIC_CATALOG.CURRENT_VALIDATION_ISSUES WHERE MODEL_NAME = 'neo4j_demo'").fetchall()
        print(f"  validation issues: {issues or 'none'}")
        print("03_query.sql")
        run(c, "03_query.sql")
    if "--drop" in sys.argv or "--only-drop" in sys.argv:
        print("99_drop.sql")
        run(c, "99_drop.sql")


main()
