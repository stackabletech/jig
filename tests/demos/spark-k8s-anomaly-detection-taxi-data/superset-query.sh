#!/usr/bin/env bash
# Runs `superset-query.py` in the Superset node. The admin password goes in on stdin, so it appears
# in no argument list and not in jig's output.
set -euo pipefail
namespace=$1

kubectl -n "$namespace" get secret superset-admin-credentials -o jsonpath='{.data.adminUser\.password}' | base64 -d |
  kubectl -n "$namespace" exec -i superset-node-default-0 -c superset -- python3 -c "$(cat superset-query.py)"
