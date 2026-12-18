#!/usr/bin/env bash
# Loads the e2e graphs into a Neo4j container, reproducibly.
#
#   NEO4J_PASSWORD=… tests/e2e/load_graph.sh <container> fixture|perf|all [--replace]
#   NEO4J_PASSWORD=… tests/e2e/load_graph.sh <container> fingerprint
#
# fixture      the 16-node graph of tests/e2e/graph/fixture.cypher (differential suite, catalogue)
# perf         200k :Unit (uid, name, plant), 600k :FEEDS (w), 500k :Bulk (k, name, v); deterministic
# all          both
# fingerprint  prints tests/e2e/graph/fingerprint.cypher's description of the loaded graph; two graphs
#              with the same output hold the same data
#
# A database that already holds nodes is refused unless --replace is given, which deletes everything first.
# Runs cypher-shell inside the container (docker exec), so it needs no client on the host.
set -euo pipefail

CONTAINER="${1:?usage: load_graph.sh <container> fixture|perf|all|fingerprint [--replace]}"
WHAT="${2:?usage: load_graph.sh <container> fixture|perf|all|fingerprint [--replace]}"
REPLACE="${3:-}"
: "${NEO4J_PASSWORD:?set NEO4J_PASSWORD (user neo4j)}"
HERE="$(cd "$(dirname "$0")" && pwd)"

cypher() { # statements on stdin
  docker exec -i -e NEO4J_PASSWORD="$NEO4J_PASSWORD" "$CONTAINER" cypher-shell -u neo4j --format plain "$@"
}

scalar() { cypher <<<"$1" | tail -n 1; }

if [[ "$WHAT" == fingerprint ]]; then
  cypher < "$HERE/graph/fingerprint.cypher"
  exit 0
fi

nodes="$(scalar 'MATCH (n) RETURN count(n);')"
if [[ "$nodes" != 0 ]]; then
  if [[ "$REPLACE" != --replace ]]; then
    echo "error: $CONTAINER already holds $nodes nodes; pass --replace to delete them first" >&2
    exit 1
  fi
  echo "deleting $nodes nodes"
  while [[ "$(scalar 'MATCH (n) WITH n LIMIT 20000 DETACH DELETE n RETURN count(*);')" != 0 ]]; do :; done
fi

# Statements one chunk at a time: plain UNWIND works on every Neo4j version (no CALL … IN TRANSACTIONS).
chunks() { # <from> <to> <size> <statement with @FROM@ and @TO@>
  local from=$1 to=$2 size=$3 stmt=$4 lo hi stmt_lo
  for ((lo = from; lo <= to; lo += size)); do
    hi=$((lo + size - 1 > to ? to : lo + size - 1))
    stmt_lo="${stmt//@FROM@/$lo}"
    echo "${stmt_lo//@TO@/$hi}"
  done
}

if [[ "$WHAT" == fixture || "$WHAT" == all ]]; then
  grep -v '^//' "$HERE/graph/fixture.cypher" | cypher >/dev/null
  echo "fixture: $(scalar 'MATCH (n) WHERE NOT n:Unit AND NOT n:Bulk RETURN count(n);') nodes"
fi

if [[ "$WHAT" == perf || "$WHAT" == all ]]; then
  cypher >/dev/null <<<'CREATE INDEX unit_uid IF NOT EXISTS FOR (u:Unit) ON (u.uid);'
  chunks 0 199999 20000 "UNWIND range(@FROM@, @TO@) AS i CREATE (:Unit {uid: i, name: 'unit-' + i, plant: 'P' + (i % 50)});" \
    | cypher >/dev/null
  cypher >/dev/null <<<'CALL db.awaitIndexes(600);'
  # Three edges per unit: to (uid * 7919 + c) mod 200000, weight w, for (w, c) in (2, 9458), (1, 104729), (3, 114187).
  chunks 0 199999 10000 "UNWIND range(@FROM@, @TO@) AS i MATCH (a:Unit {uid: i}) UNWIND [[2, 9458], [1, 104729], [3, 114187]] AS e MATCH (b:Unit {uid: (i * 7919 + e[1]) % 200000}) CREATE (a)-[:FEEDS {w: e[0]}]->(b);" \
    | cypher >/dev/null
  chunks 1 500000 50000 "UNWIND range(@FROM@, @TO@) AS k CREATE (:Bulk {k: k, name: 'n' + k, v: k / 3.0});" | cypher >/dev/null
  echo "perf: $(scalar 'MATCH (u:Unit) RETURN count(u);') units, $(scalar 'MATCH ()-[r:FEEDS]->() RETURN count(r);') feeds, $(scalar 'MATCH (b:Bulk) RETURN count(b);') bulk"
fi
