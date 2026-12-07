#!/usr/bin/env python
# Asks the API as jane.doe and as richard.roe, both with Airflow's role User. The policy in
# opa-cluster.yaml grants jane.doe a handful of requests by name and richard.roe nothing, so every
# answer is OPA's: Airflow's own role User would let both read the DAGs.
#
# Every step is safe to repeat, because `check:` retries the whole program.
import requests

BASE = "http://airflow-webserver:8080"
API = f"{BASE}/api/v2"
FORBIDDEN = {"detail": "Forbidden"}

USERS = {"jane.doe": "T8mn72D9", "richard.roe": "NvfpU518"}


def token(username, password):
    response = requests.post(
        f"{BASE}/auth/token",
        json={"username": username, "password": password},
        timeout=30,
    )
    assert response.status_code == 201, (
        f"{username}'s token got HTTP {response.status_code}: {response.text}"
    )
    return {"Authorization": f"Bearer {response.json()['access_token']}"}


headers = {username: token(username, password) for username, password in USERS.items()}


def answer(username, method, endpoint, expected, json=None):
    response = requests.request(
        method, f"{API}/{endpoint}", headers=headers[username], json=json, timeout=30
    )
    if expected == 403:
        assert response.status_code == 403 and response.json() == FORBIDDEN, (
            f"{method} {endpoint} as {username} got HTTP {response.status_code}, expected 403 {FORBIDDEN}: {response.text[:300]}"
        )
    else:
        assert response.status_code == expected, (
            f"{method} {endpoint} as {username} got HTTP {response.status_code}, expected {expected}: {response.text[:300]}"
        )


def granted(method, endpoint, expected=200, json=None):
    answer("jane.doe", method, endpoint, expected, json)
    answer("richard.roe", method, endpoint, 403, json)


# One request per rule, and per value of the fields the rule reads.
granted("GET", "config")
granted("GET", "config/section/core/option/dags_folder")
granted("GET", "connections")
granted("GET", "dags/example_trigger_target_dag")
# `~` stands for every DAG, and arrives at the policy as a null id.
granted("GET", "dags/~/dagRuns")
granted("GET", "dags/example_trigger_target_dag/dagRuns")
granted("GET", "pools")
granted("GET", "pools/default_pool")
# 409 once a retry finds the variable from the attempt before.
response = requests.post(
    f"{API}/variables",
    headers=headers["jane.doe"],
    json={"key": "myVar", "value": "1"},
    timeout=30,
)
assert response.status_code in (201, 409), (
    f"POST variables as jane.doe got HTTP {response.status_code}: {response.text}"
)
answer("richard.roe", "POST", "variables", 403, json={"key": "myVar", "value": "1"})
granted("GET", "variables/myVar")
granted("GET", "assets")
assets = requests.get(f"{API}/assets", headers=headers["jane.doe"], timeout=30).json()[
    "assets"
]
assert assets, "The example DAGs declare no assets"
# Looked up, because the ids follow the order the example DAGs are parsed in.
granted("GET", f"assets/{assets[0]['id']}")
granted("GET", "providers")

# The policy grants requests, not users: these are not in it for jane.doe either.
answer("jane.doe", "GET", "dags", 403)
answer("jane.doe", "GET", "variables", 403)
answer("jane.doe", "DELETE", "variables/myVar", 403)
# No connection exists, so a request the policy lets through ends in 404.
answer("jane.doe", "GET", "connections/postgres_default", 404)
answer("jane.doe", "GET", "connections/airflow_db", 403)
print("[OK] Every answer for jane.doe and richard.roe is the policy's")
