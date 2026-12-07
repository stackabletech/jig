#!/usr/bin/env python
# Usage: user_info.py <OPA url>
#
# <OPA url> is the discovery ConfigMap's. Looks each user of realm.json up by username through the
# user-info-fetcher, then by the id that lookup returned, and compares what comes back with the
# realm. A user Keycloak does not have must yield no user info at all.
import sys

import requests

EXPECTED = {
    "alice": {
        "groups": ["/superset-admin"],
        "customAttributes": {"department": ["engineering"]},
    },
    "bob": {"groups": [], "customAttributes": {}},
}


def query(base_url: str, payload: dict) -> dict:
    response = requests.post(
        f"{base_url.rstrip('/')}/v1/data/test",
        # Turns a failed lookup into an error rather than an undefined rule.
        params={"strict-builtin-errors": "true"},
        json={"input": payload},
        timeout=10,
    )
    assert response.status_code == 200, (
        f"{payload}: HTTP {response.status_code}: {response.text}"
    )
    return response.json().get("result", {})


def check(username: str, info: dict, expected: dict):
    assert info["username"] == username, (
        f"{username}: got username {info['username']!r}"
    )
    assert sorted(info["groups"]) == expected["groups"], (
        f"{username}: got groups {info['groups']}, expected {expected['groups']}"
    )
    assert info["customAttributes"] == expected["customAttributes"], (
        f"{username}: got customAttributes {info['customAttributes']},"
        f" expected {expected['customAttributes']}"
    )


def main(base_url: str):
    for username, expected in EXPECTED.items():
        by_name = query(base_url, {"username": username}).get(
            "currentUserInfoByUsername"
        )
        assert by_name is not None, f"{username}: no user info by username"
        check(username, by_name, expected)

        by_id = query(base_url, {"id": by_name["id"]}).get("currentUserInfoById")
        assert by_id is not None, f"{username}: no user info by id {by_name['id']}"
        check(username, by_id, expected)
        assert by_id["id"] == by_name["id"], (
            f"{username}: id {by_id['id']} != {by_name['id']}"
        )
        print(f"{username}: {by_name}")

    unknown = query(base_url, {"username": "carol"})
    assert "currentUserInfoByUsername" not in unknown, (
        f"carol is not in the realm: {unknown}"
    )
    print("carol: no user info")


if __name__ == "__main__":
    main(*sys.argv[1:])
