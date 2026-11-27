#!/usr/bin/env bash
# Passes when the application's spark-submit log shows MinIO refusing the upload as access denied.
set -euo pipefail
namespace=$1
application=$2
log=$(kubectl -n "$namespace" logs "job/$application" -c spark-submit)
if ! grep -m1 -E 'AccessDenied|Access Denied' <<<"$log"; then
  cause=$(grep -E '^(Caused by: |Exception in thread )' <<<"$log" | tail -n 1)
  echo "spark-submit of $application did not fail with AccessDenied: ${cause:-no exception in its log}" >&2
  exit 1
fi
