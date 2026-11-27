#!/usr/bin/env python
# Logs in as the directory's user, which is the whole of upstream's check, and then asks Superset who
# that user is: the names come from the directory, and the role from `userRegistrationRole`. That
# takes the login form, as a browser uses it: Superset 4.1 answers `/api/v1/me/` with 401 to an API
# token.
import re

import requests

BASE = "http://superset-node:8088"


def api_login(username, password, provider="ldap"):
    return requests.post(
        f"{BASE}/api/v1/security/login",
        json={"username": username, "password": password, "provider": provider, "refresh": True},
        timeout=30,
    )


response = api_login("integrationtest", "integrationtest")
assert response.status_code == 200, f"LDAP login failed with HTTP {response.status_code}: {response.text}"
headers = {"Authorization": f"Bearer {response.json()['access_token']}"}

databases = requests.get(f"{BASE}/api/v1/database/", headers=headers, timeout=30)
assert databases.status_code == 200, f"/api/v1/database/ got HTTP {databases.status_code}: {databases.text}"

session = requests.Session()
form = session.get(f"{BASE}/login/", timeout=30)
csrf = re.search(r'name="csrf_token"[^>]*value="([^"]+)"', form.text)
assert csrf, "The login form has no csrf_token"
session.post(
    f"{BASE}/login/",
    data={"username": "integrationtest", "password": "integrationtest", "csrf_token": csrf.group(1)},
    timeout=30,
)
me = session.get(f"{BASE}/api/v1/me/roles/", timeout=30)
assert me.status_code == 200, f"/api/v1/me/roles/ after the form login got HTTP {me.status_code}: {me.text}"
user = me.json()["result"]
expected_user = {
    "firstName": "Stackable",
    "lastName": "Integration-Test",
    "email": "integrationtest@stackable.de",
    "isActive": True,
}
actual_user = {key: user.get(key) for key in expected_user}
assert actual_user == expected_user, f"Expected user {expected_user}, got {actual_user}"
assert list(user["roles"]) == ["Admin"], f"Expected the roles ['Admin'], got {list(user['roles'])}"

# The refusals only mean something after the login above: Superset answers an unreachable directory
# with the same 401 as a wrong password.
wrong = api_login("integrationtest", "not-the-password")
assert wrong.status_code == 401 and wrong.json() == {"message": "Not authorized"}, (
    f"A wrong password got HTTP {wrong.status_code}: {wrong.text}"
)

# The admin from `credentialsSecret` is in Superset's database, not in the directory.
admin_ldap = api_login("admin", "admin")
assert admin_ldap.status_code == 401 and admin_ldap.json() == {"message": "Not authorized"}, (
    f"The database admin over LDAP got HTTP {admin_ldap.status_code}: {admin_ldap.text}"
)
admin_db = api_login("admin", "admin", provider="db")
expected = {"message": {"provider": ["Alternative authentication provider is not allowed"]}}
assert admin_db.status_code == 400 and admin_db.json() == expected, (
    f"A database login got HTTP {admin_db.status_code}: {admin_db.text}"
)
print("[OK] integrationtest logs in over LDAP as an Admin; a wrong password and a database login are refused")
