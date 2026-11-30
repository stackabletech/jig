#!/usr/bin/env bash
# Usage: check_internal_https.sh <namespace>
#
# Requires every node, coordinator and workers, to announce an https:// URI in
# `system.runtime.nodes`. That URI is the one the coordinator sends tasks and the workers send
# results to, so an http:// one means coordinator-worker traffic is plaintext however the keystores
# are configured. Trino announces https:// only with `internal-communication.https.required=true`.
#
# Asks from inside the coordinator over its plaintext port, which every combination keeps open.
set -euo pipefail

NAMESPACE="$1"
COORDINATOR=trino-coordinator-default-0
QUERY="SELECT http_uri FROM system.runtime.nodes WHERE state = 'active' ORDER BY http_uri"

exec_curl() {
  kubectl exec -n "$NAMESPACE" "$COORDINATOR" -c trino -- curl -sf --max-time 10 "$@"
}

response=$(exec_curl -X POST -H "X-Trino-User: admin" --data "$QUERY" http://localhost:8080/v1/statement)
uris=()
# Bounded, so a stuck query fails the step instead of hanging to the task deadline.
for _ in $(seq 1 30); do
  if echo "$response" | jq -e '.error' > /dev/null; then
    echo "[FAIL] Trino rejected the query: $(echo "$response" | jq -c '.error.message')"
    exit 1
  fi
  mapfile -t -O "${#uris[@]}" uris < <(echo "$response" | jq -r '.data[]?[0]')
  next=$(echo "$response" | jq -r '.nextUri // empty')
  [ -z "$next" ] && break
  response=$(exec_curl "$next")
done

# A coordinator and one worker.
if [ "${#uris[@]}" -ne 2 ]; then
  echo "[FAIL] expected 2 active nodes, Trino lists ${#uris[@]}: ${uris[*]}"
  exit 1
fi
for uri in "${uris[@]}"; do
  if [[ "$uri" != https://* ]]; then
    echo "[FAIL] a node announces $uri, so coordinator-worker traffic to it is not TLS. All nodes: ${uris[*]}"
    exit 1
  fi
done
echo "[OK] every node announces an https:// URI: ${uris[*]}"
