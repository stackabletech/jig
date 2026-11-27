#!/usr/bin/env python3
"""Who Druid lets in, asked of each process's `/status` over HTTPS from the `checks` pod.

    authcheck.py users     <namespace>    create eve, then alice, as the admin
    authcheck.py anonymous <namespace>    no credentials: 401 everywhere
    authcheck.py alice     <namespace>    a user the policy allows: 200 everywhere
    authcheck.py eve       <namespace>    a user the policy does not: 403 everywhere

Each subcommand asks once and exits non-zero naming the process and the status it got.
"""

import sys

import requests

CA = "/stackable/tls/ca.crt"
CLUSTER = "derby-druid"
AUTHENTICATOR = "MyBasicMetadataAuthenticator"
ADMIN = ("admin", "password1")
PORTS = {
    "broker": 8282,
    "coordinator": 8281,
    "historical": 8283,
    "middlemanager": 8291,
    "router": 9088,
}


def url(namespace, role, path):
    host = f"{CLUSTER}-{role}-default-headless.{namespace}.svc.cluster.local"
    return f"https://{host}:{PORTS[role]}{path}"


def fail(message):
    print(message, file=sys.stderr)
    sys.exit(1)


def create_users(namespace):
    # Every process polls the coordinator for the user database, so a user is known everywhere
    # only some time after this returns. alice comes last: once a process knows alice, it knows
    # eve, which is what lets `eve` be a single attempt after `alice` has passed.
    base = f"/druid-ext/basic-security/authentication/db/{AUTHENTICATOR}/users"
    for user in ["eve", "alice"]:
        for path, body in [
            (f"{base}/{user}", None),
            (f"{base}/{user}/credentials", {"password": user}),
        ]:
            response = requests.post(
                url(namespace, "coordinator", path),
                json=body,
                auth=ADMIN,
                verify=CA,
                timeout=30,
            )
            print(f"POST {path}: HTTP {response.status_code}")
            if response.status_code != 200:
                fail(f"POST {path}: HTTP {response.status_code}: {response.text[:500]}")


def expect(namespace, auth, expected, who):
    for role in PORTS:
        response = requests.get(
            url(namespace, role, "/status"), auth=auth, verify=CA, timeout=30
        )
        print(f"{who} on {role}: HTTP {response.status_code}")
        if response.status_code != expected:
            fail(f"{who} on {role}: HTTP {response.status_code}, expected {expected}")


if __name__ == "__main__":
    command, namespace = sys.argv[1:]
    if command == "users":
        create_users(namespace)
    elif command == "anonymous":
        expect(namespace, None, 401, "anonymous")
    elif command == "alice":
        expect(namespace, ("alice", "alice"), 200, "alice")
    elif command == "eve":
        expect(namespace, ("eve", "eve"), 403, "eve")
    else:
        fail(f"unknown command {command!r}")
