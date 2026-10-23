#!/usr/bin/env python
# Migrated from upstream's `commons/health.py`. One attempt per call; the step retries it.
#
# Usage: health.py <airflow version> [--component NAME]... [--heartbeat-after TIME]
#
# Without `--component`, every component a cluster with all roles runs has to be healthy.
# `--heartbeat-after` takes an RFC 3339 time and requires each component's latest heartbeat to be
# later, which tells a component that came back from one still reported healthy on the heartbeat it
# sent before it died. `metadatabase` sends no heartbeat, so it cannot be combined with it.
import argparse
from datetime import datetime

import requests

parser = argparse.ArgumentParser()
parser.add_argument("airflow_version")
parser.add_argument("--component", action="append")
parser.add_argument("--heartbeat-after", type=datetime.fromisoformat)
opts = parser.parse_args()

components = opts.component or ["metadatabase", "scheduler", "triggerer"]
if opts.airflow_version.startswith("2."):
    url = "http://airflow-webserver:8080/api/v1/health"
else:
    url = "http://airflow-webserver:8080/api/v2/monitor/health"
    # Only Airflow 3 reports the DAG processor, which runs as a process of its own there.
    if not opts.component:
        components.append("dag_processor")

health = requests.get(url, timeout=10).json()
states = {name: health[name]["status"] for name in components}
assert all(state == "healthy" for state in states.values()), f"Not every component is healthy: {health}"

if opts.heartbeat_after:
    for name in components:
        heartbeat = health[name][f"latest_{name}_heartbeat"]
        assert heartbeat and datetime.fromisoformat(heartbeat) > opts.heartbeat_after, (
            f"The {name}'s latest heartbeat, {heartbeat}, is not after {opts.heartbeat_after.isoformat()}"
        )
print(states)
