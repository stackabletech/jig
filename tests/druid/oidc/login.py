#!/usr/bin/env python3
"""Logs in to Druid's router through Keycloak, as a browser would, from the `checks` pod.

    login.py <namespace> <keycloak url> <username> <password>

A wrong password and an unknown user come first, and Druid has to keep sending the client back to
Keycloak after each; the next attempt uses the login that redirect started. The right password has
to land back on Druid, after which the session reads `/status` and runs a query through the
router. Without the cookie holding the user's profile the client is sent back to Keycloak, and with
that cookie altered Druid refuses to decrypt it, while the unaltered session still works.
"""

import sys

import requests
from bs4 import BeautifulSoup

CA = "/stackable/tls/ca.crt"
REFUSED = "Invalid username or password."

namespace, keycloak, username, password = sys.argv[1:]
router = f"https://druid-router-default-headless.{namespace}.svc.cluster.local:9088"
keycloak_auth = f"{keycloak}/realms/test/protocol/openid-connect/auth?"


def fail(message):
    print(message, file=sys.stderr)
    sys.exit(1)


def form_action(page):
    form = BeautifulSoup(page.text, "html.parser").form
    if form is None:
        fail(f"{page.url} has no login form")
    return form["action"]


def sent_to_keycloak(session, who):
    """Druid answers `/status` with a redirect to Keycloak, not with data. Returns Keycloak's login
    page, whose form belongs to the login Druid has just started."""
    response = session.get(
        f"{router}/status", allow_redirects=False, verify=CA, timeout=30
    )
    location = response.headers.get("Location", "")
    print(f"{who}: /status: HTTP {response.status_code} to {location}")
    if response.status_code != 302 or not location.startswith(keycloak_auth):
        fail(
            f"{who}: /status got HTTP {response.status_code} to {location!r}, expected a redirect to {keycloak_auth}"
        )
    return session.get(location, verify=CA, timeout=30)


def reads_status(session, who):
    response = session.get(
        f"{router}/status", allow_redirects=False, verify=CA, timeout=30
    )
    print(f"{who}: /status: HTTP {response.status_code}")
    if response.status_code != 200 or "version" not in response.json():
        fail(f"{who}: /status got HTTP {response.status_code}: {response.text[:300]!r}")


session = requests.Session()
page = session.get(f"{router}/unified-console.html", verify=CA, timeout=30)
callback = f"redirect_uri={requests.utils.quote(router, safe='')}%2Fdruid-ext%2Fdruid-pac4j%2Fcallback"
if not page.url.startswith(keycloak_auth) or callback not in page.url:
    fail(
        f"The console sent the client to {page.url}, expected {keycloak_auth} with {callback}"
    )
print(f"The console sends the client to {page.url}")

for user, secret, who in [
    (username, "not-the-password", f"{username} with a wrong password"),
    ("nosuchuser", "nosuchuser", "a user Keycloak does not have"),
]:
    page = session.post(
        form_action(page),
        data={"username": user, "password": secret},
        verify=CA,
        timeout=30,
    )
    if (
        not page.url.startswith(f"{keycloak}/realms/test/login-actions/authenticate")
        or REFUSED not in page.text
    ):
        fail(f"{who}: Keycloak answered at {page.url} without {REFUSED!r}")
    print(f"{who}: Keycloak says {REFUSED!r}")
    page = sent_to_keycloak(session, who)

page = session.post(
    form_action(page),
    data={"username": username, "password": password},
    verify=CA,
    timeout=30,
)
# Back at `/status`, whose redirect started this login.
if page.status_code != 200 or page.url != f"{router}/status":
    fail(
        f"{username}: the login ended at {page.url} with HTTP {page.status_code}, expected {router}/status"
    )
print(f"{username}: logged in, at {page.url}")
reads_status(session, username)

query = session.post(
    f"{router}/druid/v2/sql",
    json={"query": "SELECT COUNT(*) AS n FROM sys.servers"},
    allow_redirects=False,
    verify=CA,
    timeout=30,
)
print(f"{username}: sys.servers: HTTP {query.status_code} {query.text[:200]!r}")
if query.status_code != 200 or query.json() != [{"n": 6}]:
    fail(
        f"{username}: the query got HTTP {query.status_code}: {query.text[:300]!r}, expected six servers"
    )

PROFILE = "pac4j.session.pac4jUserProfiles"
cookies = [
    cookie for cookie in session.cookies if cookie.domain.startswith("druid-router")
]
if PROFILE not in [cookie.name for cookie in cookies]:
    fail(
        f"The login left no {PROFILE} cookie for the router: {[cookie.name for cookie in cookies]}"
    )
without, altered = requests.Session(), requests.Session()
for cookie in cookies:
    value = cookie.value
    if cookie.name == PROFILE:
        altered.cookies.set(
            cookie.name,
            value[:-8] + ("A" if value[-8] != "A" else "B") + value[-7:],
            domain=cookie.domain,
            path=cookie.path,
        )
        continue
    without.cookies.set(cookie.name, value, domain=cookie.domain, path=cookie.path)
    altered.cookies.set(cookie.name, value, domain=cookie.domain, path=cookie.path)
sent_to_keycloak(without, f"the session without {PROFILE}")
# Druid answers a cookie it cannot decrypt with HTTP 500 rather than a new login.
response = altered.get(f"{router}/status", allow_redirects=False, verify=CA, timeout=30)
print(f"the session with {PROFILE} altered: /status: HTTP {response.status_code}")
if response.status_code != 500 or "Decryption failed" not in response.text:
    fail(
        f"the session with {PROFILE} altered: /status got HTTP {response.status_code}: {response.text[:300]!r}, expected Druid to fail decrypting it"
    )
reads_status(session, f"{username} again")
