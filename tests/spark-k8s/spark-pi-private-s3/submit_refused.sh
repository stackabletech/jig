#!/usr/bin/env bash
# Passes when the application's spark-submit log shows MinIO refusing the upload to the bucket as
# access denied. The bucket is named because MinIO answers an anonymous request for a bucket that
# does not exist with AccessDenied too.
set -euo pipefail
namespace=$1
application=$2
bucket=$3
log=$(kubectl -n "$namespace" logs "job/$application" -c spark-submit)
if ! grep -m1 -E "s3a://$bucket/.*(AccessDenied|Access Denied)" <<<"$log"; then
  cause=$(grep -E '^(Caused by: |Exception in thread )' <<<"$log" | tail -n 1)
  echo "spark-submit of $application did not fail with AccessDenied on s3a://$bucket: ${cause:-no exception in its log}" >&2
  exit 1
fi
