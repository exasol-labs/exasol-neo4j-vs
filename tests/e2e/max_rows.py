"""Live check of the CONNECTION option max_rows (P7): a scan may return max_rows rows; one more fails it.

    NEO4J_E2E_ADDRESS=bolt://host:7687 NEO4J_E2E_PASSWORD=... python -I tests/e2e/max_rows.py

Creates the CONNECTION NEO4J_E2E_CAP (the e2e address with max_rows=3) and drops it at the end.
"""
import os
import pathlib
import sys

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
from harness import connect, error_message, sql_string  # noqa: E402

CAP = "NEO4J_E2E_CAP"


def scan(c, rows):
    return c.execute(f"SELECT NEO4J_VS.NEO4J_SCAN('{CAP}', 'UNWIND range(1, {rows}) AS i RETURN i AS c0') "
                     "EMITS (c0 DECIMAL(9,0))").fetchall()


def main():
    address = os.environ.get("NEO4J_E2E_ADDRESS")
    if not address:
        sys.exit("set NEO4J_E2E_ADDRESS and NEO4J_E2E_PASSWORD")
    c = connect()
    sep = "&" if "?" in address else "?"
    c.execute(f"CREATE OR REPLACE CONNECTION {CAP} TO {sql_string(address + sep + 'max_rows=3')} USER 'neo4j' "
              f"IDENTIFIED BY {sql_string(os.environ.get('NEO4J_E2E_PASSWORD', ''))}")
    try:
        assert len(scan(c, 3)) == 3, "3 rows under max_rows=3"
        try:
            scan(c, 4)
            sys.exit("max_rows: FAIL, 4 rows passed a cap of 3")
        except Exception as e:  # noqa: BLE001
            msg = error_message(e)
            assert "more than 3 rows" in msg and "max_rows" in msg, msg
            assert address.split("//")[1] not in msg, "the error repeats the address"
        print("max_rows: PASS (3 rows answered, 4 refused with the option named)")
    finally:
        c.execute(f"DROP CONNECTION IF EXISTS {CAP}")


main()
