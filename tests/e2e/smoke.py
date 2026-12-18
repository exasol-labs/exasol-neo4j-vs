"""End-to-end smoke test (P1): install dist/<arch>/libneo4j_vs.so into Exasol and call NEO4J_VS_VERSION.

    python tests/e2e/smoke.py [aarch64|x86_64]

Connects through the starter kit (`exakit info --json`). The scripts use the script language alias in
NEO4J_VS_LANGUAGE (default RUST): the alias of the Rust language container matching rust-udf-fingerprint.txt. BucketFS: copies into the kit's file-mapped bucket
when it exists (Exasol Personal, local), otherwise uploads with `exapump bucketfs cp`. Exit 0 on success.
"""
import json
import os
import pathlib
import platform
import re
import shutil
import subprocess
import sys

import pyexasol

ROOT = pathlib.Path(__file__).resolve().parents[2]
ARCH = sys.argv[1] if len(sys.argv) > 1 else {"arm64": "aarch64", "aarch64": "aarch64"}.get(platform.machine(), "x86_64")
LIB = ROOT / "dist" / ARCH / "libneo4j_vs.so"
BUCKET_DIR = "neo4j-vs"
LANGUAGE = os.environ.get("NEO4J_VS_LANGUAGE", "RUST")
BUCKET_PATH = f"/buckets/bfsdefault/default/{BUCKET_DIR}"
MAPPED = pathlib.Path.home() / ".exasol/launcher/deployments/starter-kit-local/local/runtime/exa/bucketfs/bfsdefault/default"


def connect():
    exakit = shutil.which("exakit") or str(pathlib.Path.home() / ".local/bin/exakit")
    rt = json.loads(subprocess.check_output([exakit, "info", "--json"]))["runtime"]
    host, port = rt["dsn"].split(":")
    return pyexasol.connect(dsn=f"{host}/{rt['tls_fingerprint']}:{port}", user="sys",
                            password=pathlib.Path(rt["password_file"]).read_text().strip(),
                            websocket_sslopt={"cert_reqs": 0}, autocommit=True)


def upload():
    if MAPPED.is_dir():
        (MAPPED / BUCKET_DIR).mkdir(exist_ok=True)
        shutil.copyfile(LIB, MAPPED / BUCKET_DIR / LIB.name)
    else:
        subprocess.run(["exapump", "bucketfs", "cp", "--profile", "starter-kit", str(LIB), f"{BUCKET_DIR}/{LIB.name}"],
                       check=True)


def statements(text):
    """SQL statements end with ';'; a CREATE ... SCRIPT ends at a line holding only '/'."""
    out, cur = [], []
    for line in text.splitlines():
        if not cur and (not line.strip() or line.startswith("--")):
            continue
        cur.append(line)
        is_script = re.match(r"\s*CREATE\s+(OR\s+REPLACE\s+)?\w+\s+(SCALAR|SET|ADAPTER)?\s*SCRIPT", cur[0], re.I)
        if (is_script and line.strip() == "/") or (not is_script and line.rstrip().endswith(";")):
            out.append("\n".join(cur).rstrip().rstrip(";"))
            cur = []
    return out


def main():
    if not LIB.exists():
        sys.exit(f"missing {LIB}: run scripts/build_so.sh {ARCH}")
    version = re.search(r'^version = "(.+)"', (ROOT / "Cargo.toml").read_text(), re.M).group(1)
    upload()
    c = connect()
    for stmt in statements((ROOT / "sql/install.sql").read_text().replace("${BUCKET_PATH}", BUCKET_PATH).replace("${LANGUAGE}", LANGUAGE)):
        c.execute(stmt)
    got = c.execute("SELECT NEO4J_VS.NEO4J_VS_VERSION()").fetchval()
    want = f"neo4j-vs {version} (neo4rs 0.9.0-rc.12)"
    print(f"NEO4J_VS_VERSION() = {got!r}")
    if got != want:
        sys.exit(f"FAIL: expected {want!r}")
    print(f"e2e smoke {ARCH}: PASS")


if __name__ == "__main__":
    main()
