#!/usr/bin/env python
# Usage: user_info.py <OPA url>
#
# <OPA url> is the discovery ConfigMap's. Looks alice and bob up by id through the user-info-fetcher
# and compares what comes back with the claims aas.py derives from the subject and scope it was
# asked for. The AAS has no usernames, so the fetcher reports none.
import sys

import requests


def query(base_url: str, payload: dict) -> dict:
    response = requests.post(
        f"{base_url.rstrip('/')}/v1/data/test",
        # Turns a failed lookup into an error rather than an undefined rule.
        params={"strict-builtin-errors": "true"},
        json={"input": payload},
        timeout=10,
    )
    assert response.status_code == 200, f"{payload}: HTTP {response.status_code}: {response.text}"
    return response.json().get("result", {})


def main(base_url: str):
    for user in ["alice", "bob"]:
        info = query(base_url, {"id": user}).get("currentUserInfoById")
        assert info is not None, f"{user}: no user info by id"
        expected = {
            "id": user,
            "username": None,
            "groups": [],
            # The fetcher always asks for the `openid` scope, and `sub` is the id, not an attribute.
            "customAttributes": {"e-mail": f"{user}@example.com", "company": "openid"},
        }
        assert info == expected, f"{user}: got {info}, expected {expected}"
        print(f"{user}: {info}")


if __name__ == "__main__":
    main(*sys.argv[1:])
