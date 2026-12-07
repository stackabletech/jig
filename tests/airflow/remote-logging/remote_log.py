#!/usr/bin/env python
# Reads bash_task's log of a run of `example_trigger_target_dag` through the REST API, as the admin
# from `credentials.yaml`, and requires it to come from MinIO and to hold the line the task echoed.
# One attempt per call. The step retries it.
#
# Usage: remote_log.py <run id>
#
# `dag_run.py` triggers the run with its ID as the message, so the echoed line names the run.
import sys

import requests

BASE = "http://airflow-webserver:8080"
DAG_ID = "example_trigger_target_dag"

run_id = sys.argv[1]
expected_source = (
    f"s3://my-bucket/dag_id={DAG_ID}/run_id={run_id}/task_id=bash_task/attempt=1.log"
)
expected_line = f"Here is the message: {run_id}"

token = requests.post(
    f"{BASE}/auth/token",
    json={"username": "airflow", "password": "airflow"},
    timeout=30,
)
assert token.status_code == 201, (
    f"Login failed with HTTP {token.status_code}: {token.text}"
)
response = requests.get(
    f"{BASE}/api/v2/dags/{DAG_ID}/dagRuns/{run_id}/taskInstances/bash_task/logs/1",
    params={"full_content": "true"},
    headers={
        "Authorization": f"Bearer {token.json()['access_token']}",
        "Accept": "application/json",
    },
    timeout=30,
)
assert response.status_code == 200, (
    f"Reading bash_task's log got HTTP {response.status_code}: {response.text}"
)
entries = [entry for entry in response.json()["content"] if isinstance(entry, dict)]
events = [entry.get("event", "") for entry in entries]

start = (
    events.index("::group::Log message source details")
    if "::group::Log message source details" in events
    else None
)
assert start is not None, f"bash_task's log names no source: {events}"
# Before 3.2 Airflow lists where it read the log on the group's opening line, from 3.2 on the lines
# up to its end.
sources = (
    entries[start].get("sources")
    or events[start + 1 : events.index("::endgroup::", start)]
)
assert sources == [expected_source], (
    f"bash_task's log was read from {sources}, expected only {expected_source}"
)
assert any(expected_line in event for event in events), (
    f"bash_task's log has no line {expected_line!r}: {events}"
)
print(f"bash_task's log was read from {expected_source} and has {expected_line!r}")
