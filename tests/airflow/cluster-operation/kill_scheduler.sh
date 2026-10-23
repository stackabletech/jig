#!/usr/bin/env bash
# Migrated from 11-kill-scheduler.yaml.j2. Kills the scheduler process with SIGKILL, leaving the
# container's start script and the DAG processor it started alongside running.
set -euo pipefail

scheduler_killed=false

for pid in $(cat /proc/1/task/1/children); do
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
