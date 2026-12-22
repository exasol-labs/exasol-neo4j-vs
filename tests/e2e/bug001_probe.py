"""BUG-001 probe: a global aggregate over a UNION ALL that contains a virtual table aborts Exasol's SQL process
(compiler, PushGroupByIntoUnions; Exasol Personal 2.5.0, DB 2026.2). This is Exasol's bug, not the adapter's:
any adapter that advertises a pushable aggregate triggers it.

    python -I tests/e2e/bug001_probe.py

EXPECT_FIXED = False: the probe passes while the bug reproduces (the session is lost, the database lives on,
and the documented workaround answers correctly). Once Exasol fixes it, the statement answers and the probe
fails, naming the database version: set EXPECT_FIXED = True, and the probe becomes a guard that the answer
stays right.
"""
import pathlib
import sys

import pyexasol

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
from harness import WORK, connect, error_message, neo4j_connection, virtual_schema

EXPECT_FIXED = False
VS = "NEO4J_BUG001"
PROBE = f"SELECT COUNT(*) FROM (SELECT KEY FROM {VS}.N_ASSET UNION ALL SELECT ID FROM {WORK}.BUG001_L)"
WORKAROUND = f"SELECT (SELECT COUNT(*) FROM {VS}.N_ASSET) + (SELECT COUNT(*) FROM {WORK}.BUG001_L)"


def main():
    c = connect()
    virtual_schema(c, VS, neo4j_connection(c))
    c.execute(f"CREATE SCHEMA IF NOT EXISTS {WORK}")
    c.execute(f"CREATE OR REPLACE TABLE {WORK}.BUG001_L (ID DECIMAL(20,0))")
    c.execute(f"INSERT INTO {WORK}.BUG001_L VALUES (1), (2)")
    version = c.execute("SELECT PARAM_VALUE FROM EXA_METADATA WHERE PARAM_NAME = 'databaseProductVersion'").fetchval()
    expected = c.execute(WORKAROUND).fetchval()
    print(f"database {version}; the workaround (aggregate each branch) answers {expected}")

    probe = connect()  # its own session: the bug takes the session down
    try:
        got = probe.execute(PROBE).fetchval()
        outcome = f"answered {got}"
    except pyexasol.ExaError as e:  # a lost connection, or a query error
        got, outcome = None, f"failed: {error_message(e)[:200]}"
    print(f"probe: {PROBE}\n       {outcome}")

    alive = connect().execute("SELECT 1").fetchval() == 1
    print(f"database alive afterwards: {alive}")
    if not alive:
        sys.exit("BUG-001 probe: the database did not survive")
    if EXPECT_FIXED:
        if got != expected:
            sys.exit(f"BUG-001 guard: expected {expected}, {outcome}")
        print("BUG-001 guard: PASS (fixed, and stays fixed)")
    elif got is None:
        print("BUG-001 probe: PASS (the bug still reproduces; see docs/user-guide.md §6 for the workaround)")
    else:
        sys.exit(f"BUG-001 probe: the statement {outcome} on {version} (expected {expected}): Exasol has fixed "
                 "BUG-001. Set EXPECT_FIXED = True in tests/e2e/bug001_probe.py to turn the probe into a guard.")
    c.execute(f"DROP VIRTUAL SCHEMA {VS} CASCADE")


if __name__ == "__main__":
    main()
