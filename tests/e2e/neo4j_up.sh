#!/usr/bin/env bash
# Makes sure a Neo4j container holds the e2e graphs: starts it when absent, loads the graphs into an empty
# database (about 30 s), and checks the result against tests/e2e/graph/fingerprint.expected. A container that
# already holds the graphs is reused as it is, so a persistent runner loads once.
#
#   NEO4J_PASSWORD=… tests/e2e/neo4j_up.sh [container] [host port]     (defaults: neo4j-e2e, 7687)
#
# Exasol must reach the container's bolt port: point NEO4J_E2E_ADDRESS at it as Exasol sees it.
set -euo pipefail
CONTAINER="${1:-neo4j-e2e}"
PORT="${2:-7687}"
IMAGE="${NEO4J_IMAGE:-neo4j:5.26}"
: "${NEO4J_PASSWORD:?set NEO4J_PASSWORD (user neo4j)}"
HERE="$(cd "$(dirname "$0")" && pwd)"

if [[ -z "$(docker ps -q --filter "name=^${CONTAINER}$")" ]]; then
  if [[ -n "$(docker ps -aq --filter "name=^${CONTAINER}$")" ]]; then
    docker start "$CONTAINER" >/dev/null
  else
    # APOC core (bundled in the image's labs folder) for the procedure table FEEDS_DIJKSTRA (catalogue A14).
    docker run -d --name "$CONTAINER" -p "$PORT:7687" -e "NEO4J_AUTH=neo4j/$NEO4J_PASSWORD" \
      -e 'NEO4J_PLUGINS=["apoc"]' "$IMAGE" >/dev/null
  fi
fi
for _ in $(seq 1 90); do
  docker exec -e NEO4J_PASSWORD="$NEO4J_PASSWORD" "$CONTAINER" cypher-shell -u neo4j "RETURN 1" >/dev/null 2>&1 && break
  sleep 2
done

nodes="$(docker exec -i -e NEO4J_PASSWORD="$NEO4J_PASSWORD" "$CONTAINER" cypher-shell -u neo4j --format plain \
  <<<'MATCH (n) RETURN count(n);' | tail -n 1)"
if [[ "$nodes" == 0 ]]; then
  "$HERE/load_graph.sh" "$CONTAINER" all
fi
if ! diff <("$HERE/load_graph.sh" "$CONTAINER" fingerprint 2>&1) "$HERE/graph/fingerprint.expected" >/dev/null; then
  echo "error: $CONTAINER does not hold the e2e graphs (fingerprint differs); reload with" >&2
  echo "  NEO4J_PASSWORD=… tests/e2e/load_graph.sh $CONTAINER all --replace" >&2
  exit 1
fi
echo "$CONTAINER: e2e graphs present (fingerprint matches)"
