#!/usr/bin/env python
# Logs in as the directory's user through the login form, as a browser does, and asks Airflow who
# that user is: the names come from the directory, and the role from `userRegistrationRole`. Then
# the refusals, which only mean something after that login, because Airflow answers an unreachable
# directory with the same refusal as a wrong password.
import re

import requests

BASE = "http://airflow-webserver:8080"
REFUSED = "Invalid login. Please try again."


def form_login(username, password):
    session = requests.Session()
    form = session.get(f"{BASE}/auth/login/", timeout=30)
    csrf = re.search(r'name="csrf_token"[^>]*value="([^"]+)"', form.text)
    assert csrf, "The login form has no csrf_token"
    page = session.post(
        f"{BASE}/auth/login/",
        data={"username": username, "password": password, "csrf_token": csrf.group(1)},
        timeout=30,
    )
    return session, page


session, page = form_login("integrationtest", "integrationtest")
assert page.url == f"{BASE}/", (
    f"The directory user's login ended on {page.url}, expected {BASE}/"
)
dags = session.get(f"{BASE}/api/v2/dags", timeout=30)
assert dags.status_code == 200, (
    f"/api/v2/dags after the login got HTTP {dags.status_code}: {dags.text}"
)

user = session.get(f"{BASE}/auth/fab/v1/users/integrationtest", timeout=30)
assert user.status_code == 200, (
    f"Reading the user back got HTTP {user.status_code}: {user.text}"
)
expected_user = {
    "first_name": "Stackable",
    "last_name": "Integration-Test",
    "email": "integrationtest@stackable.de",
    "roles": [{"name": "Admin"}],
    "active": True,
}
actual_user = {key: user.json().get(key) for key in expected_user}
assert actual_user == expected_user, f"Expected user {expected_user}, got {actual_user}"


def refused(username, password, what):
    session, page = form_login(username, password)
    assert page.url == f"{BASE}/auth/login/" and REFUSED in page.text, (
        f"{what} ended on {page.url} without {REFUSED!r}"
    )
    assert "_token" not in session.cookies, f"{what} was handed an API token cookie"


refused("integrationtest", "not-the-password", "A wrong password")
# The admin from `credentialsSecretName` is in Airflow's database, not in the directory.
refused("airflow", "airflow", "The database admin")

wrong = requests.post(
    f"{BASE}/auth/token",
    json={"username": "integrationtest", "password": "not-the-password"},
    timeout=30,
)
assert wrong.status_code == 401 and wrong.json() == {"detail": "Invalid credentials"}, (
    f"A token for a wrong password got HTTP {wrong.status_code}: {wrong.text}"
)
# `/auth/token` tries the directory and then Airflow's database, so the admin the form refuses above
# still gets an API token.
admin = requests.post(
    f"{BASE}/auth/token",
    json={"username": "airflow", "password": "airflow"},
    timeout=30,
)
assert admin.status_code == 201, (
    f"A token for the database admin got HTTP {admin.status_code}, expected 201: {admin.text}"
)
print(
    "[OK] integrationtest logs in over LDAP as an Admin; the form refuses a wrong password and the database admin, "
    "who still gets an API token"
)
