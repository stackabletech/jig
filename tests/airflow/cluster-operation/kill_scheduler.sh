#!/usr/bin/env bash
# Kills the scheduler process with SIGKILL, leaving the container's start script and the DAG
# processor it started alongside running.
set -euo pipefail

scheduler_killed=false

# The file has no final newline, so read reports end of file even after filling the array.
read -ra children < /proc/1/task/1/children || true
for pid in "${children[@]}"; do
    command_line=$(tr '\0' ' ' < "/proc/$pid/cmdline")

    case "$command_line" in
    *"airflow scheduler"*)
        echo "Killing the scheduler (PID $pid)"
        kill -9 "$pid"
        scheduler_killed=true
        ;;
    esac
done

if [ "$scheduler_killed" = false ]; then
    echo "No scheduler process found" >&2
    exit 1
fi
