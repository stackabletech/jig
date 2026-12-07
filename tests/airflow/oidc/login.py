#!/usr/bin/env python
# Clicks "Sign In with keycloak", logs in on Keycloak's page and lands back in Airflow, first
# directly against the webserver and then through the TLS-terminating reverse proxy. Each time a
# wrong password comes first and has to leave the user logged out.
#
#   login.py <namespace> <keycloak url> <realm> <client id> <username> <password> <first name> <last name> <email>
import sys

import requests
from bs4 import BeautifulSoup

(
    namespace,
    keycloak,
    realm,
    client_id,
    username,
    password,
    first_name,
    last_name,
    email,
) = sys.argv[1:]


def keycloak_form(page):
    form = BeautifulSoup(page.text, "html.parser").form
    assert form is not None, f"{page.url} has no login form"
    return form["action"]


def login(base):
    session = requests.Session()
    login_page = session.get(f"{base}/auth/login/keycloak?next=", timeout=30)
    assert login_page.ok, (
        f"Redirection from {base} to Keycloak failed with HTTP {login_page.status_code}"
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
    assert wrong.url.startswith(
        f"{keycloak}/realms/{realm}/login-actions/authenticate"
    ), f"A wrong password left Keycloak's login page for {wrong.url}"
    assert "Invalid username or password." in wrong.text, (
        "Keycloak did not refuse the wrong password"
    )
    anonymous = session.get(f"{base}/api/v2/dags", timeout=30)
    assert anonymous.status_code == 401 and anonymous.json() == {
        "detail": "Not authenticated"
    }, (
        f"{base}/api/v2/dags after a refused login got HTTP {anonymous.status_code}: {anonymous.text}"
    )

    home = session.post(
        keycloak_form(wrong),
        data={"username": username, "password": password},
        timeout=30,
    )
    assert home.ok, (
        f"Login through {base} failed with HTTP {home.status_code} at {home.url}"
    )
    assert home.url == f"{base}/", (
        f"Expected the Airflow home page {base}/, got {home.url}"
    )

    userinfo_url = f"{base}/auth/users/userinfo/"
    userinfo = session.get(userinfo_url, timeout=30)
    assert userinfo.ok and userinfo.url == userinfo_url, (
        f"{userinfo_url} got HTTP {userinfo.status_code} at {userinfo.url}"
    )
    rows = BeautifulSoup(userinfo.text, "html.parser").find_all("tr")
    user = {row.find("th").text.strip(): row.find("td").text.strip() for row in rows}
    expected_user = {
        "User Name": username,
        "First Name": first_name,
        "Last Name": last_name,
        "Email": email,
        "Role": "[Admin]",
    }
    actual_user = {key: user.get(key) for key in expected_user}
    assert actual_user == expected_user, (
        f"Expected user {expected_user}, got {actual_user}"
    )

    # The API takes the login's cookie, and `userRegistrationRole: Admin` may read the DAGs.
    dags = session.get(f"{base}/api/v2/dags", timeout=30)
    assert dags.status_code == 200, (
        f"{base}/api/v2/dags after the login got HTTP {dags.status_code}: {dags.text}"
    )
    return next((cookie for cookie in session.cookies if cookie.name == "_token"), None)


direct = login("http://airflow-webserver:8080")
assert direct is not None, "The direct login set no _token cookie"
assert not direct.secure, "The _token cookie is marked Secure on a plain-HTTP login"

# `trustedProxies` lets the webserver believe the proxy's X-Forwarded-Proto: without it the redirect
# back from Keycloak is built for http and the cookie is not marked Secure.
proxied = login(f"https://airflow-reverse-proxy.{namespace}.svc.cluster.local:8443")
assert proxied is not None, "The login through the reverse proxy set no _token cookie"
assert proxied.secure, (
    "The _token cookie is not marked Secure on a login through the TLS-terminating proxy"
)
print(
    f"[OK] {username} logs in through {keycloak}/realms/{realm} as an Admin, directly and through the proxy"
)
