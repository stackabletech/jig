#!/usr/bin/env python
# Runs `example_trigger_target_dag` with a message of its own and reads the outcome back through the
# REST API. `bash_task` echoes the message from the run's conf and BashOperator pushes its last line
# of output to XCom, so the XCom value shows that the conf reached a task through the executor and
# that the task's result reached the metadata database.
#
# Usage: dag_run.py <airflow version> <executor> <message> registered|trigger|check
#
# `registered` and `check` make one attempt each and are meant to be retried. `trigger` starts the
# run with the message as its ID, so a second trigger is refused with 409 instead of starting
# another.
import sys

import requests

BASE = "http://airflow-webserver:8080"
DAG_ID = "example_trigger_target_dag"
CREDENTIALS = {"username": "airflow", "password": "airflow"}
WORKER_LOG_SERVER = "http://airflow-worker-default-headless:8793/log"

expected_version, executor, message, mode = sys.argv[1:5]
RUN_ID = message
airflow3 = not expected_version.startswith("2.")
api = f"{BASE}/api/v2" if airflow3 else f"{BASE}/api/v1"
expected_line = f"Here is the message: {message}"


def login(password):
    """Airflow 3 issues a JWT; Airflow 2's API takes basic auth on every request."""
    if airflow3:
        response = requests.post(
            f"{BASE}/auth/token",
            json={**CREDENTIALS, "password": password},
            timeout=30,
        )
        if response.status_code != 201:
            return response, None
        token = response.json()["access_token"]
        return response, {"headers": {"Authorization": f"Bearer {token}"}}
    auth = {"auth": (CREDENTIALS["username"], password)}
    response = requests.get(f"{api}/dags", timeout=30, **auth)
    return response, auth if response.status_code == 200 else None


response, auth = login(CREDENTIALS["password"])
assert auth, f"Login failed with HTTP {response.status_code}: {response.text}"


def get(path, **kwargs):
    return requests.get(f"{api}{path}", timeout=30, **auth, **kwargs)


def registered():
    response = get(f"/dags/{DAG_ID}")
    assert response.status_code == 200, f"{DAG_ID} is not registered yet: HTTP {response.status_code}"


def trigger():
    requests.patch(
        f"{api}/dags/{DAG_ID}", json={"is_paused": False}, timeout=30, **auth
    ).raise_for_status()
    body = {"dag_run_id": RUN_ID, "conf": {"message": message}}
    # Airflow 3 rejects a body without `logical_date`; null means "now".
    if airflow3:
        body["logical_date"] = None
    response = requests.post(f"{api}/dags/{DAG_ID}/dagRuns", json=body, timeout=30, **auth)
    assert response.status_code in (200, 409), (
        f"Triggering {DAG_ID} got HTTP {response.status_code}: {response.text}"
    )
    print(f"Triggered {DAG_ID} as {RUN_ID} with message {message}")


def check():
    # Airflow 2 answers a refused request with 403.
    refused = 401 if airflow3 else 403
    wrong, _ = login("not-the-password")
    assert wrong.status_code == refused, f"A wrong password got HTTP {wrong.status_code}, expected {refused}"
    anonymous = requests.get(f"{api}/dags", timeout=30)
    assert anonymous.status_code == refused, (
        f"{api}/dags without credentials got HTTP {anonymous.status_code}, expected {refused}"
    )

    actual_version = get("/version").json()["version"]
    assert actual_version == expected_version, (
        f"Expected Airflow {expected_version}, the server says {actual_version}"
    )

    state = get(f"/dags/{DAG_ID}/dagRuns/{RUN_ID}").json()["state"]
    task_instances = get(f"/dags/{DAG_ID}/dagRuns/{RUN_ID}/taskInstances").json()["task_instances"]
    for task_instance in task_instances:
        print(f"{task_instance['task_id']}: {task_instance['state']} on {task_instance['hostname']}")
    assert state == "success", f"{RUN_ID} is {state}"
    assert {ti["task_id"] for ti in task_instances} == {"run_this", "bash_task"}, (
        f"Expected the tasks run_this and bash_task, got {[ti['task_id'] for ti in task_instances]}"
    )

    # The host a task ran on is what tells the executors apart: a Celery worker's pod, or a pod of
    # the task's own that KubernetesExecutor started and has since deleted.
    expected_host = "airflow-worker-default-" if executor == "celery" else "example-trigger-target-dag-"
    for task_instance in task_instances:
        assert task_instance["hostname"].startswith(expected_host), (
            f"{task_instance['task_id']} ran on {task_instance['hostname']!r}, expected a host "
            f"starting with {expected_host}"
        )

    xcom = get(f"/dags/{DAG_ID}/dagRuns/{RUN_ID}/taskInstances/bash_task/xcomEntries/return_value")
    assert xcom.status_code == 200, f"Reading bash_task's XCom got HTTP {xcom.status_code}: {xcom.text}"
    assert xcom.json()["value"] == expected_line, (
        f"Expected bash_task to return {expected_line!r}, got {xcom.json()['value']!r}"
    )

    # A KubernetesExecutor task's pod, and with it the log, is gone once the task finished, so only
    # a Celery worker can serve one back. The other executor needs remote logging for this.
    if executor == "celery":
        anonymous = requests.get(WORKER_LOG_SERVER, timeout=30)
        assert anonymous.status_code == 403, (
            f"A worker's log server answered HTTP {anonymous.status_code} without a token, expected 403"
        )
        log = requests.get(
            f"{api}/dags/{DAG_ID}/dagRuns/{RUN_ID}/taskInstances/bash_task/logs/1",
            params={"full_content": "true"},
            headers={**auth.get("headers", {}), "Accept": "application/json"},
            auth=auth.get("auth"),
            timeout=30,
        )
        assert log.status_code == 200, f"Reading bash_task's log got HTTP {log.status_code}: {log.text}"
        assert expected_line in log.text, f"bash_task's log does not contain {expected_line!r}: {log.text}"

    print(f"{DAG_ID} ran on the {executor} executor and returned {expected_line!r}")


{"registered": registered, "trigger": trigger, "check": check}[mode]()
