#!/usr/bin/env python3
"""A PR may only raise coverage floors (plan §5.3).

    baseline_only_rises.py <base coverage-baseline.toml> <head coverage-baseline.toml>

In CI the base file is `git show origin/main:coverage-baseline.toml`. Lowering or removing a floor fails
unless the PR carries the label `coverage-lowered` (approved by a CODEOWNER, with the reason in the PR),
which CI passes as ALLOW_LOWER=1.
"""
import os
import pathlib
import sys
import tomllib

base = tomllib.loads(pathlib.Path(sys.argv[1]).read_text())
head = tomllib.loads(pathlib.Path(sys.argv[2]).read_text())
problems = []
for crate, metrics in base.items():
    for metric, floor in metrics.items():
        new = head.get(crate, {}).get(metric)
        if new is None:
            problems.append(f"{crate} {metric}: floor {floor} was removed")
        elif new < floor:
            problems.append(f"{crate} {metric}: floor lowered from {floor} to {new}")
for p in problems:
    print(("allowed by label: " if os.environ.get("ALLOW_LOWER") else "") + p, file=sys.stderr)
if problems and not os.environ.get("ALLOW_LOWER"):
    print("coverage floors may only rise; see plan §5.3", file=sys.stderr)
    sys.exit(1)
n = sum(len(m) for m in head.values())
print(f"ok: {len(problems)} floor(s) lowered, allowed by the coverage-lowered label ({n} floors)" if problems
      else f"ok: no floor lowered ({n} floors)")
