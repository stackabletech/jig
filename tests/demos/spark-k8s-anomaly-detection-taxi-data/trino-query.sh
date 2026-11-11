#!/usr/bin/env bash
# Runs `trino-query.py` in the Trino coordinator, the one container with Python and a route to
# Trino's HTTPS port. The admin password goes in on stdin, so it appears in no argument list and
# not in jig's output.
set -euo pipefail
namespace=$1

kubectl -n "$namespace" get secret trino-users -o jsonpath='{.data.admin}' | base64 -d |
  kubectl -n "$namespace" exec -i trino-coordinator-default-0 -c trino -- python3 -c "$(cat trino-query.py)"
