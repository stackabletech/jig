#!/usr/bin/env bash
# Usage: fetcher_status.sh <namespace> <OpaCluster> <request body> <expected status> [<expected text>]
#
# Asks the user-info-fetcher of <OpaCluster> directly, which listens on localhost only, and requires
# <expected status>, and <expected text> in the answer when given. Through OPA every failed lookup is
# alike undefined; the fetcher's status tells an unknown user, 404, from a backend it could not
# reach, 503.
set -euo pipefail
namespace=$1 cluster=$2 body=$3 expected_status=$4 expected_text=${5:-}

response=$(kubectl exec -n "$namespace" --container user-info-fetcher "daemonset/$cluster-server-default" -- \
  curl --silent --write-out '\n%{http_code}' \
    --header 'Content-Type: application/json' --data "$body" http://127.0.0.1:9476/user)
status=${response##*$'\n'}
echo "$cluster $body: HTTP $status ${response%$'\n'*}"
if [ "$status" != "$expected_status" ]; then
  echo "$cluster: expected HTTP $expected_status, got $status" >&2
  exit 1
fi
if [ -n "$expected_text" ] && ! grep --quiet --fixed-strings "$expected_text" <<< "$response"; then
  echo "$cluster: no '$expected_text' in the answer" >&2
  exit 1
fi
