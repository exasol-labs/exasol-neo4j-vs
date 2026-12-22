#!/usr/bin/env python3
"""Coverage ratchet: per-crate floors that may only rise (docs/development.md).

    coverage_ratchet.py coverage.json lcov.info [coverage-baseline.toml]          fail if any crate metric fell
    UPDATE=1 coverage_ratchet.py coverage.json lcov.info [coverage-baseline.toml] raise floors to today's numbers

coverage.json is the full `cargo llvm-cov report --json` export, lcov.info its `--lcov` output. Floors are per
crate and per metric (lines, functions, regions), in percent. Every crate under crates/ must have a floor: a new
crate cannot slip in unmeasured. UPDATE only ever raises a floor (rounded down to 0.1 %), never lowers it.

Coverage is the union over all test binaries. Each test binary links its own copy of a library, and
llvm-cov's per-file summary keeps only the best-covered copy of each function, not the union: a function
whose branches are split between a unit test and an integration test looks partly uncovered there. So:
  * lines come from lcov.info (llvm-cov writes the merged per-line counts there);
  * a function or region is covered when any copy of it, at the same source location, ran.
"""
import json
import math
import os
import pathlib
import re
import sys
import tomllib

METRICS = ("lines", "functions", "regions")


def crate_of(filename):
    """The crate whose library code `filename` is (a crate's own tests/ and benches/ are not measured)."""
    m = re.search(r"/crates/([^/]+)/src/", filename)
    return m.group(1) if m else None


def measured(report, lcov_text):
    """{crate: {metric: percent}}, each metric the union over every test binary."""
    hits = {}  # (crate, metric) -> {location: covered?}
    def mark(crate, metric, key, covered):
        d = hits.setdefault((crate, metric), {})
        d[key] = d.get(key, False) or covered
    for f in report["data"][0]["functions"]:
        files = f["filenames"]
        first = f["regions"][0]
        crate = crate_of(files[first[5]])
        if crate:
            mark(crate, "functions", (files[first[5]], first[0], first[1]), f["count"] > 0)
        # region: [line_start, col_start, line_end, col_end, count, file_id, expanded_file_id, kind]; kind 0 = code
        for r in f["regions"]:
            c = crate_of(files[r[5]])
            if c and r[7] == 0:
                mark(c, "regions", (files[r[5]], r[0], r[1], r[2], r[3]), r[4] > 0)
    current = None
    for line in lcov_text.splitlines():
        if line.startswith("SF:"):
            current = line[3:]
        elif line.startswith("DA:") and current and crate_of(current):
            number, count = line[3:].split(",")[:2]
            mark(crate_of(current), "lines", (current, int(number)), int(count) > 0)
    out = {}
    for (crate, metric), d in hits.items():
        out.setdefault(crate, {k: 100.0 for k in METRICS})[metric] = 100.0 * sum(d.values()) / len(d) if d else 100.0
    return out


def write(path, floors):
    lines = ["# Coverage floors in percent, per crate.",
             "# Raised with `make coverage-update`. A PR may only raise them: scripts/baseline_only_rises.py.", ""]
    for crate in sorted(floors):
        lines.append(f"[{crate}]")
        lines += [f"{k} = {floors[crate][k]:.1f}" for k in METRICS]
        lines.append("")
    pathlib.Path(path).write_text("\n".join(lines))


def main():
    report = json.loads(pathlib.Path(sys.argv[1]).read_text())
    lcov_text = pathlib.Path(sys.argv[2]).read_text()
    base_path = sys.argv[3] if len(sys.argv) > 3 else "coverage-baseline.toml"
    floors = tomllib.loads(pathlib.Path(base_path).read_text()) if pathlib.Path(base_path).exists() else {}
    now = measured(report, lcov_text)
    crates = sorted(p.name for p in pathlib.Path("crates").iterdir() if (p / "Cargo.toml").exists())
    failures = []
    for crate in crates:
        if crate not in now:
            failures.append(f"{crate}: no coverage data")
            continue
        if crate not in floors and not os.environ.get("UPDATE"):
            failures.append(f"{crate}: no floor in {base_path}; run `make coverage-update` and commit it")
            continue
        for k in METRICS:
            have, floor = now[crate][k], floors.get(crate, {}).get(k, 0.0)
            status = "ok" if have + 1e-9 >= floor else "FELL"
            print(f"{crate:20s} {k:10s} {have:7.2f} %  floor {floor:6.1f} %  {status}")
            if status == "FELL":
                failures.append(f"{crate} {k}: {have:.2f} % is below the floor {floor:.1f} %")
    if os.environ.get("UPDATE"):
        new = {c: {k: max(floors.get(c, {}).get(k, 0.0), math.floor(now[c][k] * 10) / 10) for k in METRICS}
               for c in crates if c in now}
        write(base_path, new)
        print(f"floors written to {base_path} (only raised)")
        failures = [f for f in failures if "no coverage data" in f]
    if failures:
        print("\ncoverage ratchet FAILED:\n  " + "\n  ".join(failures), file=sys.stderr)
        sys.exit(1)


if __name__ == "__main__":
    main()
