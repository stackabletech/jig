#!/usr/bin/env python
# Reads the events the receiver kept and requires the COMPLETE events of one run of
# `openlineage_test_dag`: the task's, sent from wherever the executor ran it, with the task's
# inlet and outlet as its datasets, and the DAG run's, sent from the scheduler. One attempt per call;
# the step retries it.
#
# Usage: check_lineage.py <receiver URL> <run id>
#
# The run ID is also the lineage namespace airflow.yaml sets, so both are checked against it.
import json
import sys

import requests
import urllib3

DAG_ID = "openlineage_test_dag"
TASK_JOB = f"{DAG_ID}.emit_lineage"

receiver, run_id = sys.argv[1:3]

# The receiver's certificate is not the claim; Airflow verifying it is.
urllib3.disable_warnings(urllib3.exceptions.InsecureRequestWarning)
response = requests.get(f"{receiver}/events", timeout=10, verify=False)
assert response.status_code == 200, f"The receiver answered HTTP {response.status_code}"
events = [json.loads(line) for line in response.text.splitlines() if line.strip()]
received = [
    f"{e['eventType']} {e['job']['namespace']}/{e['job']['name']}" for e in events
]


def complete(job, run_facet):
    found = [
        e
        for e in events
        if e["eventType"] == "COMPLETE"
        and e["job"]["namespace"] == run_id
        and e["job"]["name"] == job
        and e["run"]["facets"].get(run_facet, {}).get("dagRun", {}).get("run_id")
        == run_id
    ]
    assert len(found) == 1, (
        f"Expected one COMPLETE event of {run_id}/{job} for run {run_id}, received {received}"
    )
    return found[0]


def datasets(event, key):
    return [{"namespace": d["namespace"], "name": d["name"]} for d in event[key]]


task = complete(TASK_JOB, "airflow")
assert datasets(task, "inputs") == [
    {"namespace": "s3://lineage-in", "name": "input.csv"}
], f"{TASK_JOB}'s inputs are {datasets(task, 'inputs')}"
assert datasets(task, "outputs") == [
    {"namespace": "s3://lineage-out", "name": "output.csv"}
], f"{TASK_JOB}'s outputs are {datasets(task, 'outputs')}"

dag = complete(DAG_ID, "airflowDagRun")
state = dag["run"]["facets"]["airflowState"]["dagRunState"]
assert state == "success", f"The DAG run's COMPLETE event reports {state}"
parent = task["run"]["facets"]["parent"]["run"]["runId"]
assert parent == dag["run"]["runId"], (
    f"The task's event names the parent run {parent}, the DAG run's event is run {dag['run']['runId']}"
)
print(
    f"Received the COMPLETE events of {TASK_JOB}, with its datasets, and of {DAG_ID}, for run {run_id}"
)
