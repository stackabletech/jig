#!/usr/bin/env python
# Creates the role `Test`, allowed to read dashboards and nothing else, and the user `tester` as an
# Admin in Superset's own database. Then each user logs in, and Superset has to hand them the roles
# OPA derives from their Keycloak groups instead of the ones its database holds: `admin` gets Admin
# and Test, `tester` only Test.
#
# Every step is safe to repeat, because `check:` retries the whole program.
import json
import re

import requests

BASE = "http://superset-node:8088"
API = f"{BASE}/api/v1"


def expect(response, status, what):
    assert response.status_code == status, (
        f"{what} got HTTP {response.status_code}, expected {status}: {response.text}"
    )
    return response.json()


login = requests.post(
    f"{API}/security/login",
    json={"username": "admin", "password": "admin", "provider": "db"},
    timeout=30,
)
token = expect(login, 200, "The admin's API login")["access_token"]
api = requests.Session()
api.headers["Authorization"] = f"Bearer {token}"
api.headers["X-CSRFToken"] = expect(
    api.get(f"{API}/security/csrf_token/", timeout=30), 200, "The CSRF token"
)["result"]


def role_id(name):
    roles = expect(api.get(f"{API}/security/roles/", timeout=30), 200, "The role list")[
        "result"
    ]
    return next((role["id"] for role in roles if role["name"] == name), None)


# Roles and permissions are looked up by name, so the check does not depend on the ids Superset
# assigns.
test_role = role_id("Test")
if test_role is None:
    test_role = expect(
        api.post(f"{API}/security/roles/", json={"name": "Test"}, timeout=30),
        201,
        "Creating Test",
    )["id"]
admin_role = role_id("Admin")

permissions = expect(
    api.get(
        f"{API}/security/permissions-resources/",
        params={"q": json.dumps({"page_size": 1000})},
        timeout=30,
    ),
    200,
    "The permission list",
)["result"]
read_dashboards = [
    p["id"]
    for p in permissions
    if p["permission"]["name"] == "can_read" and p["view_menu"]["name"] == "Dashboard"
]
assert len(read_dashboards) == 1, (
    f"Expected one can_read on Dashboard, found {read_dashboards}"
)
expect(
    api.post(
        f"{API}/security/roles/{test_role}/permissions",
        json={"permission_view_menu_ids": read_dashboards},
        timeout=30,
    ),
    200,
    "Granting Test can_read on Dashboard",
)

users = expect(api.get(f"{API}/security/users/", timeout=30), 200, "The user list")[
    "result"
]
if not any(user["username"] == "tester" for user in users):
    tester = {
        "first_name": "Test",
        "last_name": "User",
        "username": "tester",
        "email": "tester@example.com",
        "active": True,
        "password": "tester",
        "roles": [admin_role],
    }
    expect(
        api.post(f"{API}/security/users/", json=tester, timeout=30),
        201,
        "Creating tester",
    )


def form_login(username, password):
    session = requests.Session()
    form = session.get(f"{BASE}/login/", timeout=30)
    csrf = re.search(r'name="csrf_token"[^>]*value="([^"]+)"', form.text)
    assert csrf, "The login form has no csrf_token"
    session.post(
        f"{BASE}/login/",
        data={"username": username, "password": password, "csrf_token": csrf.group(1)},
        timeout=30,
    )
    return session


admin = form_login("admin", "admin")
roles = sorted(
    expect(admin.get(f"{API}/me/roles/", timeout=30), 200, "admin's /me/roles/")[
        "result"
    ]["roles"]
)
assert roles == ["Admin", "Test"], (
    f"Expected admin to have the roles ['Admin', 'Test'] from OPA, got {roles}"
)

# tester's own roles are not readable: /me/roles/ needs a permission Test does not have. What the
# roles allow shows instead. An Admin in the database, tester may read dashboards and not databases.
tester = form_login("tester", "tester")
expect(tester.get(f"{API}/dashboard/", timeout=30), 200, "tester's dashboard list")
refused = expect(
    tester.get(f"{API}/database/", timeout=30), 403, "tester's database list"
)
assert refused == {"message": "Forbidden"}, (
    f"tester's database list was refused with {refused}"
)
print(
    "[OK] admin has the roles Admin and Test, and tester only what Test allows, as OPA says"
)
