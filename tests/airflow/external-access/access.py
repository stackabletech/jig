#!/usr/bin/env python
# Talks to Airflow on the address the Listener publishes: a login, a refused wrong password, and a
# redirect built from X-Forwarded-Proto, which the webserver honours only from a peer
# `trustedProxies` names. With Celery, a worker's log server has to refuse a request without its
# internal token.
#
#   access.py <base url> <airflow version> <executor>
import sys

import requests

base, expected_version, executor = sys.argv[1:]

wrong = requests.post(
    f"{base}/auth/token",
    json={"username": "airflow", "password": "not-the-password"},
    timeout=30,
)
assert wrong.status_code == 401 and wrong.json() == {"detail": "Invalid credentials"}, (
    f"A wrong password through {base} got HTTP {wrong.status_code}: {wrong.text}"
)
login = requests.post(
    f"{base}/auth/token",
    json={"username": "airflow", "password": "airflow"},
    timeout=30,
)
assert login.status_code == 201, (
    f"The admin's token through {base} got HTTP {login.status_code}: {login.text}"
)
headers = {"Authorization": f"Bearer {login.json()['access_token']}"}
version = requests.get(f"{base}/api/v2/version", headers=headers, timeout=30)
assert version.status_code == 200 and version.json()["version"] == expected_version, (
    f"{base}/api/v2/version got HTTP {version.status_code}: {version.text}, expected Airflow {expected_version}"
)

# The trailing-slash redirect is built from the request's own scheme.
redirect = requests.get(
    f"{base}/auth/login",
    headers={"X-Forwarded-Proto": "https"},
    allow_redirects=False,
    timeout=30,
)
expected = f"https://{base.removeprefix('http://')}/auth/login/"
assert redirect.status_code == 308 and redirect.headers.get("location") == expected, (
    f"{base}/auth/login with X-Forwarded-Proto: https got HTTP {redirect.status_code} to "
    f"{redirect.headers.get('location')}, expected 308 to {expected}"
)
# The log endpoint. A 403 shows the server is up and wants the token the webserver holds.
if executor == "celery":
    log_server = requests.get(
        "http://airflow-worker-default-headless:8793/log", timeout=30
    )
    assert log_server.status_code == 403, (
        f"A worker's log server answered HTTP {log_server.status_code} without a token, expected 403"
    )

print(
    f"[OK] Airflow {expected_version} answers through {base} and trusts the forwarded scheme"
)
