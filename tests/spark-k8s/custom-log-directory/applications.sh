#!/usr/bin/env bash
# Passes when the history server lists exactly one application, SparkPi's, and it completed. Runs
# in test-runner-0.
set -euo pipefail

apps=$(curl --fail --silent --show-error http://spark-history-node:18080/api/v1/applications)
echo "$apps" | jq --compact-output '[.[] | {name, completed: .attempts[0].completed}]'

if ! echo "$apps" | jq --exit-status 'length == 1 and .[0].name == "Spark Pi" and .[0].attempts[0].completed' >/dev/null; then
  echo "expected exactly one application, Spark Pi, completed" >&2
  exit 1
fi
