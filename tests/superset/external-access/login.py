#!/usr/bin/env python
# Logs in through the address the Listener publishes, and reads the databases with the token. A
# wrong password has to be refused there too, so the answer is Superset's and not a proxy's.
#
#   login.py <base url>
import sys

import requests

base = sys.argv[1]

health = requests.get(f"{base}/health", timeout=30)
assert health.status_code == 200 and health.text == "OK", (
    f"{base}/health got HTTP {health.status_code}: {health.text}"
)

wrong = requests.post(
    f"{base}/api/v1/security/login",
    json={"username": "admin", "password": "not-the-password", "provider": "db"},
    timeout=30,
)
assert wrong.status_code == 401, (
    f"A wrong password through {base} got HTTP {wrong.status_code}: {wrong.text}"
)

login = requests.post(
    f"{base}/api/v1/security/login",
    json={"username": "admin", "password": "admin", "provider": "db"},
    timeout=30,
)
assert login.status_code == 200, (
    f"The admin login through {base} got HTTP {login.status_code}: {login.text}"
)
token = login.json()["access_token"]
databases = requests.get(
    f"{base}/api/v1/database/", headers={"Authorization": f"Bearer {token}"}, timeout=30
)
assert databases.status_code == 200, (
    f"The database list through {base} got HTTP {databases.status_code}: {databases.text}"
)
print(f"[OK] Superset answers through {base}")
