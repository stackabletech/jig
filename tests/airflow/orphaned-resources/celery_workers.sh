#!/usr/bin/env bash
# The Celery workers that answer a ping through the broker have to be exactly the given pods. A
# worker has no readiness probe, so a ready pod says only that its container runs.
#
# Usage: celery_workers.sh <worker pod>...
set -euo pipefail

expected=$(printf 'celery@%s\n' "$@" | sort)
# `inspect ping` exits non-zero when no worker answers, which the comparison below reports.
answered=$(
    celery --app airflow.providers.celery.executors.celery_executor.app inspect ping --timeout 5 2>/dev/null \
        | grep -o 'celery@[^:]*' | sort || true
)

if [ "$answered" != "$expected" ]; then
    echo "Expected these workers to answer: ${expected//$'\n'/ }"
    echo "These answered: ${answered//$'\n'/ }"
    exit 1
fi
echo "Answered: ${answered//$'\n'/ }"
