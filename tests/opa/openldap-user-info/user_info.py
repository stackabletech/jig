#!/usr/bin/env python
# Usage: user_info.py <OPA url> groupofnames|posixgroup <custom attributes: true|false>
#
# <OPA url> is the discovery ConfigMap's. Looks alice and bob up by username through the
# user-info-fetcher, then by the id that lookup returned, and compares the whole user info with the
# directory's. A user the directory does not have must leave both rules undefined, rather than hand
# the policy the fetcher's error envelope as user info.
import sys

import requests

# `readers` is the group the OpenLDAP image creates for the users it is given.
GROUPS = {
    "groupofnames": {
        "alice": ["admins", "developers", "readers"],
        "bob": ["developers", "readers"],
    },
    "posixgroup": {
        "alice": ["posix-admins", "posix-developers"],
        "bob": ["posix-developers"],
    },
}

# What the image gives each user it creates, through the `customAttributeMappings` in opa.yaml.
CUSTOM_ATTRIBUTES = {
    "alice": {
        "displayName": ["User1", "alice"],
        "hdir": ["/home/alice"],
        "surname": ["Bar1"],
    },
    "bob": {
        "displayName": ["User2", "bob"],
        "hdir": ["/home/bob"],
        "surname": ["Bar2"],
    },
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


def check(username: str, info: dict, groups: list, custom_attributes: dict):
    assert info["username"] == username, (
        f"{username}: got username {info['username']!r}"
    )
    assert sorted(info["groups"]) == groups, (
        f"{username}: got groups {info['groups']}, expected {groups}"
    )
    got = {key: sorted(values) for key, values in info["customAttributes"].items()}
    assert got == custom_attributes, (
        f"{username}: got customAttributes {info['customAttributes']}, expected {custom_attributes}"
    )


def main(base_url: str, group_style: str, with_custom_attributes: str):
    for username, groups in GROUPS[group_style].items():
        custom_attributes = (
            CUSTOM_ATTRIBUTES[username] if with_custom_attributes == "true" else {}
        )

        by_name = query(base_url, {"username": username}).get(
            "currentUserInfoByUsername"
        )
        assert by_name is not None, f"{username}: no user info by username"
        check(username, by_name, groups, custom_attributes)

        by_id = query(base_url, {"id": by_name["id"]}).get("currentUserInfoById")
        assert by_id is not None, f"{username}: no user info by id {by_name['id']}"
        check(username, by_id, groups, custom_attributes)
        assert by_id["id"] == by_name["id"], (
            f"{username}: id {by_id['id']} != {by_name['id']}"
        )
        print(f"{username}: {by_name}")

    # Not the users `check-unknown-user` asks the fetcher for, whose answer would come from the cache.
    for payload in [
        {"username": "nonexistent"},
        {"id": "ffffffff-ffff-ffff-ffff-ffffffffffff"},
    ]:
        result = query(base_url, payload)
        for rule in ["currentUserInfoByUsername", "currentUserInfoById"]:
            assert rule not in result, (
                f"{payload}: the failed lookup has to leave {rule} undefined, got {result}"
            )
        print(f"{payload}: undefined")


if __name__ == "__main__":
    main(*sys.argv[1:])
