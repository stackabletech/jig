#!/usr/bin/env bash
# A request to the REST server without Kerberos credentials has to be refused with 401 and an offer
# of Negotiate, so a server failing for another reason does not pass.
#
# The host is fully qualified: Jetty 12 (HBase 3.x) answers 400 to a host the server certificate
# does not name, and it names only fully qualified ones.
set -euo pipefail

namespace=$(cat /var/run/secrets/kubernetes.io/serviceaccount/namespace)
url="https://test-hbase-restserver-default-headless.$namespace.svc.cluster.local:8080/"

headers=$(curl -q --silent --insecure --output /dev/null --dump-header - "$url")
status=$(head -1 <<<"$headers")
if ! grep --quiet ' 401' <<<"$status"; then
  echo "$headers" >&2
  echo "expected 401 without credentials, got: $status" >&2
  exit 1
fi
if ! grep --quiet --ignore-case '^www-authenticate: negotiate' <<<"$headers"; then
  echo "$headers" >&2
  echo "401 without an offer of Negotiate" >&2
  exit 1
fi
echo "401, Negotiate offered"
