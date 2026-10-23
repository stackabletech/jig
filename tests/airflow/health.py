#!/usr/bin/env python
# Migrated from upstream's `commons/health.py`. One attempt per call; the step retries it.
#
# Usage: health.py <airflow version>
import sys

import requests

airflow_version = sys.argv[1]
components = ["metadatabase", "scheduler", "triggerer"]
if airflow_version.startswith("2."):
    url = "http://airflow-webserver:8080/api/v1/health"
else:
    url = "http://airflow-webserver:8080/api/v2/monitor/health"
    # Only Airflow 3 reports the DAG processor, which runs as a process of its own there.
    components.append("dag_processor")

health = requests.get(url, timeout=10).json()
states = {name: health[name]["status"] for name in components}
assert all(state == "healthy" for state in states.values()), f"Not every component is healthy: {health}"
print(states)
