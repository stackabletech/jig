#!/usr/bin/env bash
# Prints the script's check lines from the driver's log, and fails repeating each failed one on stderr.
set -euo pipefail
namespace=$1
pod=$(kubectl -n "$namespace" get pods -l spark-role=driver,app.kubernetes.io/instance=spark-encryption-crypto -o name)
test -n "$pod" || { echo "no driver pod" >&2; exit 1; }
lines=$(kubectl -n "$namespace" logs "$pod" -c spark | grep '^transit-encryption: ' || true)
test -n "$lines" || { echo "the driver logged no check, see: kubectl -n $namespace logs $pod -c spark" >&2; exit 1; }
echo "$lines"
if failed=$(grep ' FAILED ' <<<"$lines"); then
  echo "$failed" >&2
  exit 1
fi
