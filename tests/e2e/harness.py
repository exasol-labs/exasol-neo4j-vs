"""Shared helpers for the e2e suites: the Exasol session, the Neo4j CONNECTION, virtual schemas, result bags.

The Neo4j the suites read is an Exasol CONNECTION holding the fixture graph (tests/e2e/load_graph.sh):
  NEO4J_E2E_CONNECTION  its name (default NEO4J_READER, the local study setup), or
  NEO4J_E2E_ADDRESS     the bolt address as Exasol sees it; the harness then creates CONNECTION NEO4J_E2E
                        with user neo4j and NEO4J_E2E_PASSWORD (CI).
The library must be installed first (`make e2e`).
"""
import json
import os
import pathlib
import re
import sys
from collections import Counter
from decimal import Decimal, InvalidOperation

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
from smoke import connect as _connect  # noqa: E402

HERE = pathlib.Path(__file__).resolve().parent
ROOT = HERE.parents[1]
PATTERNS = (HERE / "graph" / "patterns.json").read_text()
WORK = "NEO4J_E2E_WORK"  # a plain schema for snapshots and helper tables


def sql_string(s):
    return "'" + s.replace("'", "''") + "'"


def connect():
    c = _connect()
    c.execute("ALTER SESSION SET QUERY_CACHE = 'OFF'")
    return c


def neo4j_connection(c):
    """The name of the CONNECTION to the fixture graph; created from the environment when asked to."""
    address = os.environ.get("NEO4J_E2E_ADDRESS")
    if address:
        password = os.environ.get("NEO4J_E2E_PASSWORD", "")
        c.execute(f"CREATE OR REPLACE CONNECTION NEO4J_E2E TO {sql_string(address)} USER 'neo4j' "
                  f"IDENTIFIED BY {sql_string(password)}")
        return "NEO4J_E2E"
    return os.environ.get("NEO4J_E2E_CONNECTION", "NEO4J_READER")


def virtual_schema(c, name, connection, **props):
    """(Re)creates a virtual schema on NEO4J_VS.NEO4J_ADAPTER with the e2e patterns and U_DEPENDS_ON."""
    props.setdefault("UNDIRECTED_TABLES", "DEPENDS_ON")
    extra = "".join(f" {k} = {sql_string(v)}" for k, v in props.items())
    c.execute(f"DROP VIRTUAL SCHEMA IF EXISTS {name} CASCADE")
    c.execute(f"CREATE VIRTUAL SCHEMA {name} USING NEO4J_VS.NEO4J_ADAPTER WITH "
              f"CONNECTION_NAME = {sql_string(connection)} PATTERNS = {sql_string(PATTERNS)}{extra}")


def tables(c, schema):
    return [r[0] for r in c.execute(
        f"SELECT TABLE_NAME FROM SYS.EXA_ALL_VIRTUAL_TABLES WHERE TABLE_SCHEMA = {sql_string(schema)} ORDER BY 1")]


def norm(v, places=9):
    """A value as both sides of a comparison see it: numbers by value, floats to `places` digits."""
    if isinstance(v, float):
        return round(v, places)
    if isinstance(v, (Decimal, str)):
        try:
            return round(Decimal(str(v)), places).normalize()
        except (InvalidOperation, ValueError):
            return v
    return v


def bag(rows, places=9):
    return Counter(tuple(norm(x, places) for x in r) for r in rows)


def explain(c, sql):
    """The pushdown SQL of each pushdown Exasol made for `sql`."""
    return [r[1] for r in c.execute("EXPLAIN VIRTUAL " + sql).fetchall()]


def strategy(pushdown_sql):
    """How a pushdown was answered: cypher (one statement), split (Exasol works around it), tables, empty."""
    if "FROM DUAL WHERE FALSE" in pushdown_sql:
        return "empty"
    scans = pushdown_sql.count("NEO4J_SCAN(")
    if scans > 1:
        return "tables"
    # One statement: the pushdown is the scan itself. Split: Exasol SQL around one scan.
    return "cypher" if re.match(r'\s*SELECT [\w."]+\.NEO4J_SCAN\(', pushdown_sql) else "split"


def error_message(e):
    m = re.search(r"message\s+=>\s+(.*)", str(e))
    return (m.group(1) if m else str(e)).strip()[:400]


def write_json(path, data):
    pathlib.Path(path).write_text(json.dumps(data, indent=1, default=str) + "\n")
