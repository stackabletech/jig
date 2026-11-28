#!/usr/bin/env bash
# Backs up the security index of the OpenSearch at <host>:<port> to /tmp/backup, or restores it from
# there, authenticated by the admin certificate.
#
#     security_admin.sh backup|restore <host> <port>
set -euo pipefail

action=$1
host=$2
port=$3

case $action in
  backup) target=(-backup /tmp/backup) ;;
  restore) target=(-cd /tmp/backup) ;;
  *) echo "unknown action $action" >&2; exit 1 ;;
esac

cd /stackable/opensearch
plugins/opensearch-security/tools/securityadmin.sh \
  -cacert config/tls/ca.crt \
  -cert config/tls-client/tls.crt \
  -key config/tls-client/tls.key \
  --hostname "$host" \
  --port "$port" \
  "${target[@]}"
ls -l /tmp/backup
