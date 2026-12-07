#!/usr/bin/env python
# Usage:
#   dashboard.py create <Superset URL> <title>
#   dashboard.py read <Superset URL> <title>
#
# `create` stores a dashboard in Superset's metadata database through the API; `read` finds it by
# title. Both log in as the admin from `superset-admin-credentials`.
import sys

import requests


def login(base_url: str) -> requests.Session:
    session = requests.Session()
    response = session.post(
        f"{base_url}/api/v1/security/login",
        json={
            "username": "admin",
            "password": "admin",
            "provider": "db",
            "refresh": True,
        },
        timeout=30,
    )
    assert response.status_code == 200, (
        f"Login failed with HTTP {response.status_code}: {response.text}"
    )
    session.headers["Authorization"] = f"Bearer {response.json()['access_token']}"
    # A write needs the CSRF token, and the session cookie it is bound to.
    response = session.get(f"{base_url}/api/v1/security/csrf_token/", timeout=30)
    assert response.status_code == 200, (
        f"Fetching the CSRF token got HTTP {response.status_code}"
    )
    session.headers["X-CSRFToken"] = response.json()["result"]
    session.headers["Referer"] = base_url
    return session


def create(base_url: str, title: str):
    response = login(base_url).post(
        f"{base_url}/api/v1/dashboard/", json={"dashboard_title": title}, timeout=30
    )
    assert response.status_code == 201, (
        f"Creating the dashboard got HTTP {response.status_code}: {response.text}"
    )
    print(f"created dashboard {response.json()['id']}: {title}")


def read(base_url: str, title: str):
    response = login(base_url).get(
        f"{base_url}/api/v1/dashboard/",
        params={"q": f"(filters:!((col:dashboard_title,opr:eq,value:'{title}')))"},
        timeout=30,
    )
    assert response.status_code == 200, (
        f"Listing dashboards got HTTP {response.status_code}: {response.text}"
    )
    titles = [dashboard["dashboard_title"] for dashboard in response.json()["result"]]
    assert titles == [title], f"Expected one dashboard titled {title!r}, found {titles}"
    print(f"found dashboard: {title}")


if __name__ == "__main__":
    command, base_url, title = sys.argv[1:]
    {"create": create, "read": read}[command](base_url.rstrip("/"), title)
