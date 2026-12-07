#!/usr/bin/env python
# Lists and reads DAGs as jane.doe, whom the policy allows everything and whose role Public allows
# nothing, and as john.doe, whom the policy allows nothing and whose role Admin allows everything.
# One attempt per call. The step retries it.
import requests

BASE = "http://airflow-webserver:8080"
API = f"{BASE}/api/v2"
DAG_ID = "example_trigger_target_dag"
FORBIDDEN = {"detail": "Forbidden"}
USERS = {"airflow": "airflow", "jane.doe": "T8mn72D9", "john.doe": "T8mn72D9"}


def headers(username):
    response = requests.post(
        f"{BASE}/auth/token",
        json={"username": username, "password": USERS[username]},
        timeout=30,
    )
    assert response.status_code == 201, (
        f"{username}'s token got HTTP {response.status_code}: {response.text}"
    )
    return {"Authorization": f"Bearer {response.json()['access_token']}"}


def get(username, path, **params):
    return requests.get(
        f"{API}/{path}", headers=headers(username), params=params, timeout=30
    )


# Airflow answers with at most 100 DAGs a page, so a listing is its total and its first page.
def listed(username, **params):
    response = get(username, "dags", **params)
    assert response.status_code == 200, (
        f"Listing the DAGs as {username} got HTTP {response.status_code}: {response.text[:300]}"
    )
    body = response.json()
    return body["total_entries"], [dag["dag_id"] for dag in body["dags"]]


every_dag = listed("airflow")
assert every_dag[0] > 0, "The admin is listed no DAG"
assert listed("airflow", dag_id_pattern=DAG_ID) == (1, [DAG_ID]), (
    f"The admin is not listed {DAG_ID}"
)

for path in [f"dags/{DAG_ID}", "dags"]:
    refused = get("john.doe", path)
    assert refused.status_code == 403 and refused.json() == FORBIDDEN, (
        f"GET {path} as john.doe got HTTP {refused.status_code}, expected 403 {FORBIDDEN}: {refused.text[:300]}"
    )

direct = get("jane.doe", f"dags/{DAG_ID}")
assert direct.status_code == 200 and direct.json()["dag_id"] == DAG_ID, (
    f"GET dags/{DAG_ID} as jane.doe got HTTP {direct.status_code}: {direct.text[:300]}"
)
jane_listed = listed("jane.doe")
assert jane_listed == every_dag, (
    f"jane.doe, whom the policy allows every DAG, is listed {jane_listed}, the admin {every_dag}"
)
jane_found = listed("jane.doe", dag_id_pattern=DAG_ID)
assert jane_found == (1, [DAG_ID]), (
    f"Looking for {DAG_ID}, jane.doe is listed {jane_found}"
)
print(
    f"jane.doe is listed all {every_dag[0]} DAGs and reads {DAG_ID}; john.doe is refused both"
)
