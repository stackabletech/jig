#!/usr/bin/env python
# Finds the database the DruidConnection imported and asks Druid, through Superset's SQL Lab, which
# servers it has. Only a Druid has `sys.servers`, so the rows show the query reached it.
#
#   query_druid.py <database name> <sqlalchemy uri>
import sys

import requests

BASE = "http://test-superset-node:8088"
API = f"{BASE}/api/v1"
name, uri = sys.argv[1:]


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
names = [db["database_name"] for db in databases]
assert names.count(name) == 1, (
    f"Expected one database named {name}, Superset has {names}"
)
database_id = next(db["id"] for db in databases if db["database_name"] == name)

database = expect(
    api.get(f"{API}/database/{database_id}/connection", timeout=30),
    200,
    f"Reading {name}",
)["result"]
assert database["sqlalchemy_uri"] == uri, (
    f"{name} points at {database['sqlalchemy_uri']}, expected {uri}"
)

result = expect(
    api.post(
        f"{API}/sqllab/execute/",
        json={
            "database_id": database_id,
            "runAsync": False,
            "sql": "SELECT server_type FROM sys.servers",
        },
        timeout=60,
    ),
    200,
    f"The query against {name}",
)
server_types = sorted({row["server_type"] for row in result["data"]})
expected = [
    "broker",
    "coordinator",
    "historical",
    "middle_manager",
    "overlord",
    "router",
]
assert server_types == expected, (
    f"Druid lists the server types {server_types}, expected {expected}"
)
print(f"[OK] Superset queries Druid through {name}, which lists {server_types}")
