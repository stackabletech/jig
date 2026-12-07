#!/usr/bin/env python
# Logs in through the API, and through the login form, as a browser does. The form
# login is what reaches `/api/v1/me/` on every Superset version: 4.1 answers it with 401 to an API
# token.
import re
import sys

import requests

BASE = "http://superset-node:8088"
expected_version = sys.argv[1]


def api_login(password):
    return requests.post(
        f"{BASE}/api/v1/security/login",
        json={
            "username": "admin",
            "password": password,
            "provider": "db",
            "refresh": True,
        },
        timeout=30,
    )


wrong = api_login("not-the-password")
assert wrong.status_code == 401, (
    f"A wrong password got HTTP {wrong.status_code}, expected 401"
)

response = api_login("admin")
assert response.status_code == 200, (
    f"Login failed with HTTP {response.status_code}: {response.text}"
)
token = response.json()["access_token"]

anonymous = requests.get(f"{BASE}/api/v1/database/", timeout=30)
assert anonymous.status_code == 401, (
    f"/api/v1/database/ without a token got HTTP {anonymous.status_code}"
)
databases = requests.get(
    f"{BASE}/api/v1/database/", headers={"Authorization": f"Bearer {token}"}, timeout=30
)
assert databases.status_code == 200, (
    f"/api/v1/database/ got HTTP {databases.status_code}: {databases.text}"
)
assert databases.json()["count"] == 0, (
    f"Expected no databases, got {databases.json()['ids']}"
)

session = requests.Session()
form = session.get(f"{BASE}/login/", timeout=30)
csrf = re.search(r'name="csrf_token"[^>]*value="([^"]+)"', form.text)
assert csrf, "The login form has no csrf_token"
session.post(
    f"{BASE}/login/",
    data={"username": "admin", "password": "admin", "csrf_token": csrf.group(1)},
    timeout=30,
)

me = session.get(f"{BASE}/api/v1/me/", timeout=30)
assert me.status_code == 200, (
    f"/api/v1/me/ after the form login got HTTP {me.status_code}: {me.text}"
)
user = me.json()["result"]
expected_user = {
    "username": "admin",
    "first_name": "Superset",
    "last_name": "Admin",
    "email": "admin@superset.com",
    "is_active": True,
}
actual_user = {key: user.get(key) for key in expected_user}
assert actual_user == expected_user, f"Expected user {expected_user}, got {actual_user}"

# The frontend's package.json is static and needs no login. Superset 4.1 has no `/version`.
package = requests.get(f"{BASE}/static/assets/package.json", timeout=30)
assert package.status_code == 200, (
    f"/static/assets/package.json got HTTP {package.status_code}"
)
actual_version = package.json()["version"]
assert actual_version == expected_version, (
    f"Expected Superset {expected_version}, the server says {actual_version}"
)
