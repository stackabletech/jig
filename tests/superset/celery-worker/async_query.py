#!/usr/bin/env python
# Runs a query in SQL Lab asynchronously and reads its result back. Superset hands an async query to
# Celery and answers 202 with the query pending, so the result can only come from a worker, through
# the Redis results backend.
#
# Every step is safe to repeat, because `check:` retries the whole program.
import time

import requests

BASE = "http://superset-node:8088"
API = f"{BASE}/api/v1"
DATABASE = "postgresql-integrationtest"


def expect(response, status, what):
    assert response.status_code == status, (
        f"{what} got HTTP {response.status_code}, expected {status}: {response.text}"
    )
    return response.json()


api = requests.Session()
login = api.post(
    f"{API}/security/login",
    json={"username": "admin", "password": "admin", "provider": "db", "refresh": True},
    timeout=30,
)
api.headers["Authorization"] = (
    f"Bearer {expect(login, 200, 'The admin login')['access_token']}"
)
api.headers["X-CSRFToken"] = expect(
    api.get(f"{API}/security/csrf_token/", timeout=30), 200, "The CSRF token"
)["result"]
api.headers["Referer"] = BASE

databases = expect(api.get(f"{API}/database/", timeout=30), 200, "The database list")[
    "result"
]
database_id = next(
    (db["id"] for db in databases if db["database_name"] == DATABASE), None
)
if database_id is None:
    database = {
        "database_name": DATABASE,
        "sqlalchemy_uri": "postgresql+psycopg2://superset:superset@superset-postgresql:5432/superset",
        "expose_in_sqllab": True,
        "allow_run_async": True,
    }
    database_id = expect(
        api.post(f"{API}/database/", json=database, timeout=30),
        201,
        "Creating the database",
    )["id"]

started = api.post(
    f"{API}/sqllab/execute/",
    json={
        "database_id": database_id,
        "runAsync": True,
        "sql": "SELECT username FROM public.ab_user",
    },
    timeout=30,
)
query = expect(started, 202, "Starting the async query")["query"]
assert query["state"] == "pending", (
    f"The async query started in state {query['state']}, expected pending"
)

deadline = time.monotonic() + 60
while True:
    result = expect(
        api.get(f"{API}/query/{query['queryId']}", timeout=30), 200, "Reading the query"
    )["result"]
    if result["status"] not in ("pending", "running"):
        break
    assert time.monotonic() < deadline, (
        f"The query is still {result['status']} after 60s: no Celery worker took it"
    )
    time.sleep(1)
assert result["status"] == "success", (
    f"The query ended {result['status']}: {result.get('error_message')}"
)

rows = expect(
    api.get(
        f"{API}/sqllab/results/",
        params={"q": f"(key:'{result['results_key']}')"},
        timeout=30,
    ),
    200,
    "Reading the results from the results backend",
)["data"]
assert {"username": "admin"} in rows, (
    f"Expected the admin user among the rows, got {rows}"
)
print(
    f"[OK] a Celery worker ran query {query['queryId']}, and its rows came back from Redis"
)
