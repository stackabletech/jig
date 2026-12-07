#!/usr/bin/env python
# Clicks "Sign In with keycloak", logs in on Keycloak's page and lands back in Superset, and first
# fails to with a wrong password.
#
#   login.py <keycloak url> <realm> <client id> <username> <password> <first name> <last name> <email>
import json
import sys

import requests
from bs4 import BeautifulSoup

BASE = "http://superset-node:8088"
keycloak, realm, client_id, username, password, first_name, last_name, email = sys.argv[
    1:
]

session = requests.Session()


def keycloak_form(page):
    form = BeautifulSoup(page.text, "html.parser").form
    assert form is not None, f"{page.url} has no login form"
    return form["action"]


login_page = session.get(f"{BASE}/login/keycloak?next=", timeout=30)
assert login_page.ok, (
    f"Redirection from Superset to Keycloak failed with HTTP {login_page.status_code}"
)
expected_auth = f"{keycloak}/realms/{realm}/protocol/openid-connect/auth?response_type=code&client_id={client_id}&"
assert login_page.url.startswith(expected_auth), (
    f"Expected the Keycloak login page, got {login_page.url}"
)

wrong = session.post(
    keycloak_form(login_page),
    data={"username": username, "password": "not-the-password"},
    timeout=30,
)
assert wrong.url.startswith(f"{keycloak}/realms/{realm}/login-actions/authenticate"), (
    f"A wrong password left Keycloak's login page for {wrong.url}"
)
assert "Invalid username or password." in wrong.text, (
    "Keycloak did not refuse the wrong password"
)
me = session.get(f"{BASE}/api/v1/me/", timeout=30)
assert me.status_code == 401, (
    f"Superset after a refused login got HTTP {me.status_code}, expected 401"
)

welcome = session.post(
    keycloak_form(wrong), data={"username": username, "password": password}, timeout=30
)
assert welcome.ok, f"Login failed with HTTP {welcome.status_code}"
assert welcome.url == f"{BASE}/superset/welcome/", (
    f"Expected the Superset welcome page, got {welcome.url}"
)

# The user is read from this page, because /users/userinfo/ redirects a Public user away to it.
app = BeautifulSoup(welcome.text, "html.parser").find(id="app")
assert app is not None, "The welcome page has no #app element"
user = json.loads(app["data-bootstrap"])["user"]
expected_user = {
    "username": username,
    "firstName": first_name,
    "lastName": last_name,
    "email": email,
    "isAnonymous": False,
    "roles": {"Public": []},
}
actual_user = {key: user.get(key) for key in expected_user}
assert actual_user == expected_user, f"Expected user {expected_user}, got {actual_user}"

# Logged in, so a 403 rather than the 401 above: the default `userRegistrationRole`, Public, may not
# read the databases.
databases = session.get(f"{BASE}/api/v1/database/", timeout=30)
assert databases.status_code == 403, (
    f"/api/v1/database/ as a Public user got HTTP {databases.status_code}"
)
print(
    f"[OK] {username} logs in through {keycloak}/realms/{realm} as a Public user; a wrong password is refused"
)
