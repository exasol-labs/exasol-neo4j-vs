"""Capture how the prototype scan UDFs turn Neo4j values into Exasol values: the scan conversion fixture.

For each case (a Cypher expression and an EMITS type) this runs, in the local Exasol:
  * NEOX.CYPHER_SCAN     the prototype's Java UDF (neo4j-java-driver 5.28),
  * NEOX.CYPHER_SCAN_RS  the prototype's Rust UDF (neo4rs 0.8),
  * NEO4J_VS.NEO4J_SCAN  this project's scan UDF (tests/e2e/smoke.py installs it),
  * Exasol's own conversion of the same value where one exists (`CAST(<literal> AS <type>)`),
and records each result as Exasol's text of the stored value (`CAST(C0 AS VARCHAR(2000000))`), or "ERROR".

    pyexasol-python -I tests/e2e/capture_scan_values.py   # writes crates/neo4j-vs-udf/tests/fixtures/scan_values.json

Needs the prototype's scripts (prototype/10_scan_udf.sql, prototype/rust-scan) and the CONNECTION NEO4J_READER.
The password is read from the starter kit's credentials file at run time and never printed.
"""
import json
import pathlib
import sys

import pyexasol

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
from smoke import connect

ROOT = pathlib.Path(__file__).resolve().parents[2]

OUT = ROOT / "crates/neo4j-vs-udf/tests/fixtures/scan_values.json"
UDFS = {"java": "NEOX.CYPHER_SCAN", "proto_rust": "NEOX.CYPHER_SCAN_RS", "rust": "NEO4J_VS.NEO4J_SCAN"}

TEXT = "VARCHAR(2000)"
# (cypher expression, EMITS type, SQL literal of the same value for Exasol's own CAST, or None)
CASES = [
    # strings and the text of other values (S11)
    ("'abc'", TEXT, None), ("''", TEXT, None), ("'é😀\\t\"q\"'", TEXT, None),
    ("1", TEXT, None), ("-7", TEXT, None), ("9007199254740993", TEXT, None),
    ("1.5", TEXT, None), ("1.0", TEXT, None), ("-0.0", TEXT, None), ("0.1 + 0.2", TEXT, None),
    ("1e7", TEXT, None), ("1.5e7", TEXT, None), ("9999999.0", TEXT, None), ("1e-3", TEXT, None),
    ("1e-4", TEXT, None), ("1.23e-5", TEXT, None), ("1e21", TEXT, None), ("1e300", TEXT, None),
    ("0.0/0.0", TEXT, None), ("1.0/0.0", TEXT, None), ("-1.0/0.0", TEXT, None),
    ("true", TEXT, None), ("false", TEXT, None),
    ("[1, 2]", TEXT, None), ("['a', 'b']", TEXT, None), ("[1, 'a', null, 1.5, true]", TEXT, None),
    ("[]", TEXT, None), ("[[1], ['x']]", TEXT, None), ("['say \"hi\"']", TEXT, None),
    ("{a: 1, b: 'x'}", TEXT, None),
    ("date('2024-01-02')", TEXT, None), ("localdatetime('2024-01-02T03:04:05')", TEXT, None),
    ("localdatetime('2024-01-02T03:04')", TEXT, None), ("localdatetime('2024-01-02T03:04:05.120')", TEXT, None),
    ("localtime('03:04:05')", TEXT, None), ("datetime('2024-01-02T03:04:05Z')", TEXT, None),
    ("duration('P1DT2H')", TEXT, None), ("point({x: 1.0, y: 2.0})", TEXT, None),
    ("'abcdef'", "VARCHAR(3)", None), ("null", TEXT, None),
    # integers
    ("1", "DECIMAL(18,0)", "1"), ("-1", "DECIMAL(18,0)", "-1"), ("9007199254740993", "DECIMAL(18,0)", None),
    ("9223372036854775807", "DECIMAL(36,0)", None), ("123456789012345678", "DECIMAL(18,0)", None),
    ("1234567890123456789", "DECIMAL(18,0)", None), ("7", "DECIMAL(18,2)", "7"), ("7", "DECIMAL(9,0)", "7"),
    # floats into DECIMAL
    ("1.0", "DECIMAL(18,0)", "1.0"), ("1.4", "DECIMAL(18,0)", "1.4"), ("1.5", "DECIMAL(18,0)", "1.5"),
    ("2.5", "DECIMAL(18,0)", "2.5"), ("-1.5", "DECIMAL(18,0)", "-1.5"), ("1.005", "DECIMAL(18,2)", "1.005"),
    ("1.25", "DECIMAL(18,2)", "1.25"), ("1.234", "DECIMAL(18,2)", "1.234"), ("-0.125", "DECIMAL(18,2)", "-0.125"),
    ("0.1 + 0.2", "DECIMAL(18,2)", None), ("1e20", "DECIMAL(36,0)", "1e20"), ("1.5", "DECIMAL(36,3)", "1.5"),
    ("0.0/0.0", "DECIMAL(18,0)", None), ("1e30", "DECIMAL(18,0)", None),
    ("'12'", "DECIMAL(18,0)", None), ("true", "DECIMAL(18,0)", None),
    # DOUBLE
    ("1", "DOUBLE", None), ("1.5", "DOUBLE", None), ("0.1 + 0.2", "DOUBLE", None), ("9007199254740993", "DOUBLE", None),
    ("1.0/0.0", "DOUBLE", None), ("'1.5'", "DOUBLE", None),
    # BOOLEAN
    ("true", "BOOLEAN", None), ("false", "BOOLEAN", None), ("1", "BOOLEAN", None), ("'true'", "BOOLEAN", None),
    # DATE and TIMESTAMP
    ("date('2024-01-02')", "DATE", None), ("localdatetime('2024-01-02T03:04:05')", "DATE", None),
    ("'2024-01-02'", "DATE", None),
    ("localdatetime('2024-01-02T03:04:05.123456')", "TIMESTAMP", None),
    ("localdatetime('2024-01-02T03:04:05.123456')", "TIMESTAMP(6)", None),
    ("localdatetime('2024-01-02T03:04:05.123456789')", "TIMESTAMP(9)", None),
    ("date('2024-01-02')", "TIMESTAMP", None), ("datetime('2024-01-02T03:04:05Z')", "TIMESTAMP", None),
    # edge cases
    ("-7", "DECIMAL(18,0)", "-7"), ("-16", TEXT, None), ("[-1, -128]", TEXT, None),
    ("0.0/0.0", "DOUBLE", None), ("-1.0/0.0", "DOUBLE", None), ("-0.0", "DOUBLE", None),
    ("1e308 * 10", TEXT, None), ("4.9e-324", TEXT, None), ("123456789.125", TEXT, None), ("0.5", TEXT, None),
    ("8.41e21", TEXT, None), ("2.82879384806159e17", TEXT, None), ("1.0e23", TEXT, None), ("2e-322", TEXT, None),
    ("1.1e-320", TEXT, None), ("5e-324 * 3", TEXT, None), ("1.7976931348623157e308", TEXT, None), ("2.2250738585072014e-308", TEXT, None),
    ("0.001", TEXT, None), ("9999999.999999998", TEXT, None), ("123.456", TEXT, None), ("-1.5e-10", TEXT, None),
    ("100.0", TEXT, None), ("1234567.0", TEXT, None), ("12345678.9", TEXT, None),
    (r"['a\\b', 'tab\there']", TEXT, None), ("{z: 1, a: 2, m: [1]}", TEXT, None), ("{}", TEXT, None),
    ("{name: 'x', key: 1, iri: 'y', zeta: true, alpha: null}", TEXT, None),
    ("{id: 1, x: 2, y: 3, label: 4, type: 5, value: 6, count: 7, since: 8, weight: 9, k1: 10, k2: 11, b: 12}", TEXT, None),
    ("datetime('2024-01-02T03:04:05+01:00')", TEXT, None),
    ("datetime('2024-01-02T03:04:05[Europe/Berlin]')", TEXT, None),
    ("datetime('2024-01-02T03:04:05.000000001Z')", TEXT, None),
    ("localdatetime('2024-01-02T03:04:00')", TEXT, None), ("localdatetime('2024-01-02T00:00')", TEXT, None),
    ("localtime('03:04:05.123456789')", TEXT, None), ("localtime('03:04')", TEXT, None),
    ("time('03:04:05+02:00')", TEXT, None), ("date('-0001-01-01')", TEXT, None), ("date('+10000-01-01')", TEXT, None),
    ("duration('PT0S')", TEXT, None), ("duration('P1Y2M3DT4H5M6.5S')", TEXT, None), ("duration('-PT1.5S')", TEXT, None),
    ("point({x: 1.0, y: 2.0, z: 3.0})", TEXT, None), ("point({longitude: 1.5, latitude: 2.5})", TEXT, None),
    ("[date('2024-01-02'), point({x: 1, y: 2})]", TEXT, None),
    # NULL into every type
    ("null", "DECIMAL(18,0)", None), ("null", "DOUBLE", None), ("null", "BOOLEAN", None), ("null", "DATE", None),
    ("null", "TIMESTAMP", None),
    # graph values (the compiler never returns them; a pattern table's expression column could)
    ("MATCH (n) WITH n ORDER BY elementId(n) LIMIT 1 RETURN n AS c0", TEXT, None),
    ("MATCH ()-[r]->() WITH r ORDER BY elementId(r) LIMIT 1 RETURN r AS c0", TEXT, None),
    ("MATCH p = ()-[r]->() WITH p, r ORDER BY elementId(r) LIMIT 1 RETURN p AS c0", TEXT, None),
    ("MATCH p = ()-[r]->()-[]->() WITH p, r ORDER BY elementId(r) LIMIT 1 RETURN p AS c0", TEXT, None),
    ("MATCH p = ()<-[r]-()-[]->() WITH p, r ORDER BY elementId(r) LIMIT 1 RETURN p AS c0", TEXT, None),
    ("MATCH (n) WITH n ORDER BY elementId(n) LIMIT 1 RETURN [n.name, size(labels(n))] AS c0", TEXT, None),
]


def sql_string(s):
    return "'" + s.replace("'", "''") + "'"


def run(c, sql):
    try:
        rows = c.execute(sql).fetchall()
        return [r[0] for r in rows]
    except pyexasol.ExaError:  # the UDF's message is not part of the fixture: only that it failed
        return "ERROR"


def main():
    c = connect()
    out = []
    for expr, typ, literal in CASES:
        cypher = expr if expr.startswith(("MATCH", "UNWIND")) else f"RETURN {expr} AS c0"
        rec = {"cypher": cypher, "type": typ}
        for key, udf in UDFS.items():
            rec[key] = run(c, f"SELECT CAST(C0 AS VARCHAR(2000000)) FROM "
                              f"(SELECT {udf}('NEO4J_READER', {sql_string(cypher)}) EMITS (C0 {typ}))")
        if literal is not None:
            rec["exasol_cast"] = run(c, f"SELECT CAST(CAST(CAST({literal} AS DOUBLE) AS {typ}) AS VARCHAR(2000000))")
        out.append(rec)
        print(json.dumps(rec, ensure_ascii=False))
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps(out, indent=1, ensure_ascii=False) + "\n")


if __name__ == "__main__":
    main()
