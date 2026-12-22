#!/usr/bin/env bash
# Layering rules (docs/development.md, Layout), from the resolved dependency graph:
#   core:     only serde, serde_json, thiserror, regex (+ workspace testkit as a dev-dependency)
#   bolt:     core's set + neo4rs, tokio, chrono, neo4j-vs-core
#   udf:      the only crate allowed to depend on exasol-udf-sdk / -macros
#   testkit:  never a normal (non-dev) dependency of anything
set -euo pipefail
cd "$(dirname "$0")/.."
# Fail closed: if cargo tree cannot resolve the graph, the gate fails instead of seeing "no dependencies".
tree() { cargo tree --locked "$@" --prefix none --format '{p}' || { echo "layering: cargo tree $* failed" >&2; exit 1; }; }
direct() { local out; out="$(tree -p "$1" -e normal --depth 1)" || exit 1; tail -n +2 <<< "$out" | awk '{print $1}' | sort -u; }
fail=0
check() { # crate allowed...
  local crate="$1" deps; shift
  deps="$(direct "$crate")" || exit 1
  for dep in $deps; do
    if ! printf '%s\n' "$@" | grep -qx "$dep"; then echo "layering: $crate must not depend on $dep" >&2; fail=1; fi
  done
}
check neo4j-vs-core serde serde_json thiserror regex
check neo4j-vs-bolt serde serde_json thiserror regex neo4rs tokio chrono neo4j-vs-core
check neo4j-vs-testkit proptest neo4j-vs-core regex
for sdk in exasol-udf-sdk exasol-udf-macros; do
  out="$(tree --workspace -e normal -i "$sdk" --depth 1)" || exit 1
  users=$(tail -n +2 <<< "$out" | awk '{print $1}' | sort -u | grep -v '^exasol-udf' || true)
  for u in $users; do [[ "$u" == neo4j-vs-udf ]] || { echo "layering: only neo4j-vs-udf may depend on $sdk (found $u)" >&2; fail=1; }; done
done
# `cargo tree -i` fails when nothing depends on the package with these edges: that is the expected case here.
users=$(cargo tree --locked --workspace -e normal -i neo4j-vs-testkit --depth 1 --prefix none --format '{p}' 2>/dev/null | tail -n +2 | awk '{print $1}' || true)
[[ -z "$users" ]] || { echo "layering: neo4j-vs-testkit is dev-only, but is a normal dependency of: $users" >&2; fail=1; }
[[ $fail == 0 ]] && echo "ok: layering rules hold"
exit $fail
