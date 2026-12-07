#!/usr/bin/env python3
"""OpenSearch Dashboards, asked over HTTPS from the `checks` pod as a person in a browser would.

Every request verifies the certificate of OpenSearch Dashboards against the CA of the `tls`
SecretClass, which checks.yaml mounts. Each subcommand asks once and exits non-zero with the
reason.

    dashboards_check.py <url> status       <user> <password> <plugin>,...
    dashboards_check.py <url> sample-data  <user> <password>
    dashboards_check.py <url> refused      <user> <password>

`status` logs in and wants the overall state and every plugin named green. `sample-data` logs in,
installs the web logs and flights sample data, and wants both index patterns saved. `refused`
wants the login refused by OpenSearch, and the status page refused to a session without one.
"""

import sys

import requests

CA = "/stackable/tls/ca.crt"


def login(url, user, password):
    session = requests.Session()
    session.verify = CA
    session.headers.update({"osd-xsrf": "true"})
    response = session.post(
        f"{url}/auth/login", json={"username": user, "password": password}, timeout=30
    )
    if response.status_code != 200:
        sys.exit(
            f"login as {user} answered {response.status_code}: {response.text[:300]}"
        )
    return session


def status(url, user, password, plugins):
    plugins = plugins.split(",")
    response = login(url, user, password).get(f"{url}/api/status", timeout=30)
    if response.status_code != 200:
        sys.exit(f"/api/status answered {response.status_code}: {response.text[:300]}")
    body = response.json()
    version = body["version"]["number"]
    overall = body["status"]["overall"]["state"]
    states = {
        s["id"].removeprefix("plugin:").removesuffix(f"@{version}"): s["state"]
        for s in body["status"]["statuses"]
    }
    not_green = {
        p: states.get(p, "missing") for p in plugins if states.get(p) != "green"
    }
    if overall != "green" or not_green:
        sys.exit(f"overall {overall}, plugins not green: {not_green}")
    print(f"OpenSearch Dashboards {version} green, with {len(plugins)} plugins green")


def sample_data(url, user, password):
    session = login(url, user, password)
    for name in ["logs", "flights"]:
        response = session.post(f"{url}/api/sample_data/{name}", timeout=120)
        if response.status_code != 200:
            sys.exit(
                f"installing sample data {name} answered {response.status_code}: {response.text[:300]}"
            )
    response = session.get(
        f"{url}/api/saved_objects/_find?fields=title&per_page=10000&type=index-pattern",
        timeout=30,
    )
    titles = {o["attributes"]["title"] for o in response.json()["saved_objects"]}
    wanted = {
        "opensearch_dashboards_sample_data_logs",
        "opensearch_dashboards_sample_data_flights",
    }
    if not wanted <= titles:
        sys.exit(f"index patterns {sorted(titles)}, expected {sorted(wanted)}")
    print(f"index patterns saved: {sorted(titles)}")


def refused(url, user, password):
    session = requests.Session()
    session.verify = CA
    session.headers.update({"osd-xsrf": "true"})
    response = session.post(
        f"{url}/auth/login", json={"username": user, "password": password}, timeout=30
    )
    reason = response.headers.get("www-authenticate")
    print(f"login as {user}: {response.status_code} {reason!r} {response.text[:200]}")
    if response.status_code != 401:
        sys.exit(
            f"expected the login to be refused with 401, got {response.status_code}"
        )
    # The security plugin answers 401 to every failed login, a timeout reaching OpenSearch included,
    # and names the cause only in this header.
    if reason != "Authentication Exception":
        sys.exit(
            f"expected OpenSearch to refuse the credentials, the login failed with {reason!r}"
        )
    response = session.get(f"{url}/api/status", timeout=30)
    print(f"/api/status without a login: {response.status_code} {response.text[:200]}")
    if response.status_code != 401:
        sys.exit(
            f"expected /api/status to be refused with 401, got {response.status_code}"
        )


if __name__ == "__main__":
    url, command, *args = sys.argv[1:]
    {"status": status, "sample-data": sample_data, "refused": refused}[command](
        url, *args
    )
