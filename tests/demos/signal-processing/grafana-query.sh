#!/usr/bin/env bash
# Asks Grafana's `postgres` datasource, the one the dashboards use, for the rows NiFi wrote, so a
# wrong datasource URL, password or TLS mode fails here rather than as an empty panel.
#
# curl runs in the TimescaleDB pod because the Grafana image has no shell. The admin password goes
# in on stdin and reaches curl as a config file, so it appears in no argument list and not in jig's
# output.
set -euo pipefail
namespace=$1

# shellcheck disable=SC2016 # expanded by the shell in the container
kubectl -n "$namespace" get secret grafana -o jsonpath='{.data.admin-password}' | base64 -d |
  kubectl -n "$namespace" exec -i postgresql-timescaledb-0 -c timescaledb -- bash -c '
    set -euo pipefail
    read -r password || true
    password=${password//\\/\\\\}
    password=${password//\"/\\\"}
    grafana() { curl -sS --fail-with-body --max-time 20 --config <(printf "user = \"admin:%s\"\n" "$password") -H "Content-Type: application/json" "http://grafana/api/$@"; }
    # The stack provisions the datasource without a uid, so Grafana generates one, and
    # /api/ds/query takes nothing else. The dashboards say uid `postgres`, which is its name.
    uid=$(grafana datasources/name/postgres | sed -E "s/.*\"uid\":\"([^\"]+)\".*/\1/")
    result=$(grafana ds/query -d "{\"queries\":[{\"refId\":\"A\",\"datasource\":{\"uid\":\"$uid\"},\"rawSql\":\"SELECT count(*) FROM conditions\",\"format\":\"table\"}]}") ||
      { echo "$result" >&2; exit 1; }
    count=$(echo "$result" | sed -nE "s/.*\"values\":\[\[([0-9]+)\]\].*/\1/p")
    echo "Grafana reads ${count:-no} rows from conditions"
    [ "${count:-0}" -gt 0 ] || { echo "$result" >&2; exit 1; }
  '
