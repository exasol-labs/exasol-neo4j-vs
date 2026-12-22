"""End-to-end test of the adapter: create, refresh and alter a virtual schema on the fixture graph.

    python -I tests/e2e/adapter_e2e.py [--capture]

Needs `make e2e` (the library installed in NEO4J_VS) and the prototype's virtual schema NEO_RS on the
fixture graph (CONNECTION NEO4J_READER). The test virtual schema NEO4J_E2E gets the same CONNECTION_NAME
and PATTERNS as NEO_RS, so its catalog must equal NEO_RS's: tables, columns, types, adapter notes.

--capture also writes crates/neo4j-vs-core/tests/fixtures/catalog_neo_rs.json: Neo4j's schema procedure
rows (read through NEO4J_SCAN), the properties, and NEO_RS's catalog. `tests/catalog_parity.rs` rebuilds the
catalog from those rows offline.
"""
import json
import pathlib
import sys

import pyexasol

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
from smoke import connect

ROOT = pathlib.Path(__file__).resolve().parents[2]
FIXTURE = ROOT / "crates/neo4j-vs-core/tests/fixtures/catalog_neo_rs.json"
VS = "NEO4J_E2E"
REFERENCE = "NEO_RS"
SEP = "|~|"

failures: list[str] = []


def check(ok, what):
    print(("ok   " if ok else "FAIL ") + what)
    if not ok:
        failures.append(what)


def sql_string(s):
    return "'" + s.replace("'", "''") + "'"


def catalog(c, schema):
    """{table: (table notes, [(column, type, notes), ...])}, notes parsed as JSON."""
    tables = {t: (json.loads(n), []) for t, n in c.execute(
        f"SELECT TABLE_NAME, ADAPTER_NOTES FROM SYS.EXA_ALL_VIRTUAL_TABLES WHERE TABLE_SCHEMA = {sql_string(schema)}")}
    for t, col, typ, notes in c.execute(
            "SELECT C.COLUMN_TABLE, C.COLUMN_NAME, C.COLUMN_TYPE, V.ADAPTER_NOTES FROM SYS.EXA_ALL_COLUMNS C "
            "JOIN SYS.EXA_ALL_VIRTUAL_COLUMNS V ON V.COLUMN_SCHEMA = C.COLUMN_SCHEMA "
            "AND V.COLUMN_TABLE = C.COLUMN_TABLE AND V.COLUMN_NAME = C.COLUMN_NAME "
            f"WHERE C.COLUMN_SCHEMA = {sql_string(schema)} ORDER BY C.COLUMN_TABLE, C.COLUMN_ORDINAL_POSITION"):
        tables[t][1].append((col, typ, json.loads(notes)))
    return tables


def prototype_kinds(tables):
    """The tables of the kinds the prototype knew: P6 added list, catalogue, procedure and undirected tables.
    Two later fixes are undone, as in catalog_parity.rs: the `text` flag of non-strings shown as text (P3-01) and
    the `P_` prefix of a property named like a reserved word (P3-02). `deliberate()` lists where they apply."""
    def column(col, typ, notes):
        notes = {k: v for k, v in notes.items() if k != "text"}
        if col.startswith("P_") and notes.get("prop", "").upper() == col[2:]:
            col = col[2:]
        return col, typ, notes
    return {t: (n, [column(*c) for c in cols]) for t, (n, cols) in tables.items()
            if n.get("kind") in ("node", "rel", "pattern")}


def deliberate(tables):
    """The columns where the catalog differs from the prototype's on purpose (see prototype_kinds)."""
    text = sorted(f"{t}.{c}" for t, (_, cols) in tables.items() for c, _, n in cols if n.get("text"))
    renamed = sorted(f"{t}.{c}" for t, (_, cols) in tables.items() for c, _, n in cols
                     if c.startswith("P_") and n.get("prop", "").upper() == c[2:])
    return text, renamed


def properties(c, schema):
    return dict(c.execute("SELECT PROPERTY_NAME, PROPERTY_VALUE FROM SYS.EXA_ALL_VIRTUAL_SCHEMA_PROPERTIES "
                          f"WHERE SCHEMA_NAME = {sql_string(schema)}").fetchall())


def error_of(c, sql):
    try:
        c.execute(sql)
    except pyexasol.ExaError as e:  # pyexasol raises ExaQueryError; its text holds the server message
        return str(e)
    return None


def procedure_rows(c, connection):
    """The two schema procedures' rows, through NEO4J_SCAN; lists joined with SEP."""
    def join(x):
        return f"reduce(s = '', v IN coalesce({x}, []) | s + v + '{SEP}')"
    nodes = (f"CALL db.schema.nodeTypeProperties() YIELD nodeLabels, propertyName, propertyTypes "
             f"RETURN {join('nodeLabels')} AS c0, propertyName AS c1, {join('propertyTypes')} AS c2")
    rels = (f"CALL db.schema.relTypeProperties() YIELD relType, propertyName, propertyTypes "
            f"RETURN relType AS c0, propertyName AS c1, {join('propertyTypes')} AS c2")

    def rows(cypher):
        got = c.execute(f"SELECT * FROM (SELECT NEO4J_VS.NEO4J_SCAN({sql_string(connection)}, {sql_string(cypher)}) "
                        "EMITS (C0 VARCHAR(2000000), C1 VARCHAR(2000000), C2 VARCHAR(2000000))) ORDER BY 1, 2, 3")
        def split(v):
            return [x for x in (v or "").split(SEP) if x]
        return [[split(r[0]), r[1], split(r[2])] for r in got.fetchall()]

    nodes_rows = [[r[0], r[1], r[2]] for r in rows(nodes)]
    rels_rows = [[(r[0][0] if r[0] else None), r[1], r[2]] for r in rows(rels)]
    return nodes_rows, rels_rows


def main():
    c = connect()
    props = properties(c, REFERENCE)
    connection, patterns = props["CONNECTION_NAME"], props["PATTERNS"]
    reference = catalog(c, REFERENCE)

    if "--capture" in sys.argv:
        nodes, rels = procedure_rows(c, connection)
        FIXTURE.write_text(json.dumps({
            "properties": {"CONNECTION_NAME": connection, "PATTERNS": patterns},
            "nodes": nodes, "rels": rels,
            "tables": {t: {"notes": n, "columns": [list(x) for x in cols]} for t, (n, cols) in sorted(reference.items())},
        }, indent=1, sort_keys=True) + "\n")
        print(f"wrote {FIXTURE.relative_to(ROOT)}: {len(nodes)} node rows, {len(rels)} relationship rows, "
              f"{len(reference)} tables")

    c.execute(f"DROP VIRTUAL SCHEMA IF EXISTS {VS} CASCADE")
    create = (f"CREATE VIRTUAL SCHEMA {VS} USING NEO4J_VS.NEO4J_ADAPTER WITH "
              f"CONNECTION_NAME = {sql_string(connection)} PATTERNS = {sql_string(patterns)}")
    c.execute(create)
    built = catalog(c, VS)
    ours = prototype_kinds(built)
    shown, renamed = deliberate(built)
    check(shown == ["N_ASSET.TAGS", "N_CRITICAL.TAGS"], f"create: the lists shown as text are {shown}")
    check(renamed == ["R_HAS_TYPE.P_ASSERTION"], f"create: the reserved-word columns are {renamed}")
    check(sorted(ours) == sorted(reference), f"create: the same {len(reference)} tables as {REFERENCE}")
    for t in sorted(reference):
        check(ours.get(t) == reference[t], f"create: {t} has {REFERENCE}'s columns, types and notes")

    # Query results agree with the prototype's virtual schema.
    for q in ["SELECT COUNT(*), COUNT(DISTINCT NAME) FROM {s}.N_ASSET",
              "SELECT A.NAME AS SRC, B.NAME AS DST FROM {s}.N_ASSET A JOIN {s}.R_DEPENDS_ON D ON D.START_ID = A.NODE_ID "
              "JOIN {s}.N_ASSET B ON B.NODE_ID = D.END_ID ORDER BY 1, 2",
              "SELECT COUNT(*) FROM {s}.DEPENDS_ON_REACH"]:
        a = c.execute(q.format(s=VS)).fetchall()
        b = c.execute(q.format(s=REFERENCE)).fetchall()
        check(a == b, f"query agrees with {REFERENCE} ({len(a)} rows): {q.format(s='…')[:70]}")
    # Generated comments reach Exasol's dictionary, on every table and every column.
    bare = c.execute(f"SELECT TABLE_NAME FROM EXA_ALL_TABLES WHERE TABLE_SCHEMA = {sql_string(VS)} "
                     "AND TABLE_COMMENT IS NULL").fetchall()
    bare += c.execute(f"SELECT COLUMN_TABLE || '.' || COLUMN_NAME FROM EXA_ALL_COLUMNS WHERE COLUMN_SCHEMA = "
                      f"{sql_string(VS)} AND COLUMN_COMMENT IS NULL").fetchall()
    check(bare == [], f"create: every table and column has a comment (none missing: {bare[:3]})")
    (comment,) = c.execute(f"SELECT TABLE_COMMENT FROM EXA_ALL_TABLES WHERE TABLE_SCHEMA = {sql_string(VS)} "
                           "AND TABLE_NAME = 'N_ASSET'").fetchone()
    check(comment.startswith("Nodes with label :Asset"), f"create: N_ASSET's comment is {comment[:40]!r}…")
    explain = c.execute(f"EXPLAIN VIRTUAL SELECT COUNT(*) FROM {VS}.N_ASSET").fetchall()
    check("NEO4J_VS.NEO4J_SCAN(" in str(explain), "pushdown calls the NEO4J_SCAN next to the adapter")

    c.execute(f"ALTER VIRTUAL SCHEMA {VS} REFRESH")
    check(prototype_kinds(catalog(c, VS)) == reference, "refresh: catalog unchanged")
    c.execute(f"ALTER VIRTUAL SCHEMA {VS} REFRESH TABLES N_ASSET")
    check(prototype_kinds(catalog(c, VS)) == reference, "refresh tables N_ASSET: catalog unchanged")

    c.execute(f"ALTER VIRTUAL SCHEMA {VS} SET TYPE_OVERRIDES = '{{\"N_ASSET.NAME\": \"VARCHAR(40) UTF8\"}}'")
    after = prototype_kinds(catalog(c, VS))
    name_type = [t for col, t, _ in after["N_ASSET"][1] if col == "NAME"]
    check(name_type == ["VARCHAR(40) UTF8"], f"set TYPE_OVERRIDES: N_ASSET.NAME is {name_type}")
    c.execute(f"ALTER VIRTUAL SCHEMA {VS} SET TYPE_OVERRIDES = ''")
    check(prototype_kinds(catalog(c, VS)) == reference, "unset TYPE_OVERRIDES: catalog back to the discovered types")

    c.execute(f"ALTER VIRTUAL SCHEMA {VS} SET PATTERNS = '{{}}'")
    check(sorted(prototype_kinds(catalog(c, VS))) == sorted(t for t in reference if t[:2] in ("N_", "R_")),
          "set PATTERNS = {}: the pattern tables are gone")
    c.execute(f"ALTER VIRTUAL SCHEMA {VS} SET PATTERNS = {sql_string(patterns)}")
    check(prototype_kinds(catalog(c, VS)) == reference, "set PATTERNS back: catalog restored")

    c.execute(f"ALTER VIRTUAL SCHEMA {VS} SET JOIN_PUSHDOWN = 'OFF'")
    plan = str(c.execute(f"EXPLAIN VIRTUAL SELECT COUNT(*) FROM {VS}.N_ASSET").fetchall())
    check("count(" not in plan.lower(), "JOIN_PUSHDOWN = 'OFF': the aggregate stays in Exasol")
    q = "SELECT COUNT(*) FROM {s}.N_ASSET A JOIN {s}.R_DEPENDS_ON D ON D.START_ID = A.NODE_ID"
    check(c.execute(q.format(s=VS)).fetchall() == c.execute(q.format(s=REFERENCE)).fetchall(),
          "JOIN_PUSHDOWN = 'OFF': a join still answers the same")
    c.execute(f"ALTER VIRTUAL SCHEMA {VS} SET JOIN_PUSHDOWN = ''")
    plan = str(c.execute(f"EXPLAIN VIRTUAL SELECT COUNT(*) FROM {VS}.N_ASSET").fetchall())
    check("count(" in plan.lower(), "JOIN_PUSHDOWN unset: the aggregate is pushed again")

    # Refused changes leave the virtual schema as it was, and say what to fix.
    for stmt, want in [
        (f"ALTER VIRTUAL SCHEMA {VS} SET JOIN_PUSHDWN = 'OFF'", "Did you mean JOIN_PUSHDOWN?"),
        (f"ALTER VIRTUAL SCHEMA {VS} SET JOIN_PUSHDOWN = 'MAYBE'", "JOIN_PUSHDOWN must be 'ON'"),
        (f"ALTER VIRTUAL SCHEMA {VS} SET PATTERNS = '{{\"x\": 1}}'", "PATTERNS is not valid"),
        (f"ALTER VIRTUAL SCHEMA {VS} SET TYPE_OVERRIDES = '{{\"N_ASSET.NOPE\": \"DATE\"}}'",
         "TYPE_OVERRIDES names N_ASSET.NOPE"),
        (f"ALTER VIRTUAL SCHEMA {VS} SET CONNECTION_NAME = 'NO_SUCH_CONNECTION'",
         "cannot read CONNECTION NO_SUCH_CONNECTION"),
        (f"ALTER VIRTUAL SCHEMA {VS} SET SCAN_UDF = 'X; DROP'", "write SCHEMA.SCRIPT"),
    ]:
        e = error_of(c, stmt)
        check(e is not None and want in e and "NEO4J_ADAPTER: " in e, f"refused: {stmt[len(VS) + 21:]}  ->  {want}")
    left = properties(c, VS)
    check(left == {"CONNECTION_NAME": connection, "PATTERNS": patterns},
          f"refused changes left the properties as they were: {sorted(left)}")
    check(prototype_kinds(catalog(c, VS)) == reference, "refused changes left the catalog as it was")

    e = error_of(c, f"CREATE VIRTUAL SCHEMA {VS}_BAD USING NEO4J_VS.NEO4J_ADAPTER WITH PATTERNS = '{{}}'")
    check(e is not None and "CONNECTION_NAME is not set" in e, "create without CONNECTION_NAME is refused")

    c.execute(f"DROP VIRTUAL SCHEMA {VS} CASCADE")
    gone = c.execute(f"SELECT COUNT(*) FROM SYS.EXA_ALL_VIRTUAL_SCHEMAS WHERE SCHEMA_NAME = {sql_string(VS)}").fetchval()
    check(gone == 0, "drop")

    if failures:
        sys.exit(f"adapter e2e: {len(failures)} FAILED")
    print("adapter e2e: PASS")


if __name__ == "__main__":
    main()
