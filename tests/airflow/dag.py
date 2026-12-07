#!/usr/bin/env python
# Asks Airflow's REST API about one DAG, as the admin from `credentials.yaml`. One attempt per call;
# a `check:` step retries it.
#
# Usage: dag.py <dag id> parsed-from <file>
#        dag.py <dag id> trigger <run id>
#        dag.py <dag id> task-state <run id> <task id> <state>
#        dag.py <dag id> succeeded <run id> [<task id>=<XCom return value>]...
#
# `parsed-from` requires the DAG to be registered from that file, which tells a mounted DAG from one
# of Airflow's examples with the same ID. `trigger` starts the run under the given ID, so a second
# trigger is refused with 409 instead of starting another.
import sys

import requests

BASE = "http://airflow-webserver:8080"
api = f"{BASE}/api/v2"

dag_id, mode, *args = sys.argv[1:]

token = requests.post(
    f"{BASE}/auth/token",
    json={"username": "airflow", "password": "airflow"},
    timeout=30,
)
assert token.status_code == 201, (
    f"Login failed with HTTP {token.status_code}: {token.text}"
)
headers = {"Authorization": f"Bearer {token.json()['access_token']}"}


def get(path):
    return requests.get(f"{api}{path}", headers=headers, timeout=30)


def parsed_from(fileloc):
    response = get(f"/dags/{dag_id}/details")
    assert response.status_code == 200, (
        f"{dag_id} is not registered: HTTP {response.status_code}"
    )
    actual = response.json()["fileloc"]
    assert actual == fileloc, f"{dag_id} was parsed from {actual}, expected {fileloc}"
    print(f"{dag_id} is parsed from {actual}")


def trigger(run_id):
    requests.patch(
        f"{api}/dags/{dag_id}", json={"is_paused": False}, headers=headers, timeout=30
    ).raise_for_status()
    # A body without `logical_date` is rejected; null means "now".
    body = {"dag_run_id": run_id, "logical_date": None}
    response = requests.post(
        f"{api}/dags/{dag_id}/dagRuns", json=body, headers=headers, timeout=30
    )
    assert response.status_code in (200, 409), (
        f"Triggering {dag_id} got HTTP {response.status_code}: {response.text}"
    )
    print(f"Triggered {dag_id} as {run_id}")


def task_state(run_id, task_id, expected):
    actual = get(f"/dags/{dag_id}/dagRuns/{run_id}/taskInstances/{task_id}").json()[
        "state"
    ]
    assert actual == expected, f"{task_id} in {run_id} is {actual}, expected {expected}"
    print(f"{task_id} in {run_id} is {actual}")


def succeeded(run_id, *xcoms):
    task_instances = get(f"/dags/{dag_id}/dagRuns/{run_id}/taskInstances").json()[
        "task_instances"
    ]
    for ti in task_instances:
        print(f"{ti['task_id']}: {ti['state']} on {ti['hostname']}, {ti['duration']} s")
    state = get(f"/dags/{dag_id}/dagRuns/{run_id}").json()["state"]
    assert state == "success", f"{run_id} is {state}"
    for xcom in xcoms:
        task_id, expected = xcom.split("=", 1)
        path = f"/dags/{dag_id}/dagRuns/{run_id}/taskInstances/{task_id}/xcomEntries/return_value"
        response = get(path)
        assert response.status_code == 200, (
            f"Reading {task_id}'s XCom got HTTP {response.status_code}: {response.text}"
        )
        actual = response.json()["value"]
        assert actual == expected, (
            f"{task_id} returned {actual!r}, expected {expected!r}"
        )
        print(f"{task_id} returned {actual!r}")


{
    "parsed-from": parsed_from,
    "trigger": trigger,
    "task-state": task_state,
    "succeeded": succeeded,
}[mode](*args)
