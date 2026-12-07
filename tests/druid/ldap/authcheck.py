#!/usr/bin/env python3
"""Who Druid lets in through the directory, asked of each process's `/status` over HTTPS from the
`checks` pod.

    authcheck.py <namespace> logins            the directory's user in, everyone else out
    authcheck.py <namespace> refused <user>    the directory's user out, for a reason only the
                                               process's log names

Each subcommand asks once and exits non-zero naming the process, the client and the status.

Druid answers a wrong password with "User authentication failed." and anyone it cannot find in
the directory, or cannot ask, with a bare 401. The caller tells those two apart from the log.
"""

import sys

import requests

CA = "/stackable/tls/ca.crt"
CLUSTER = "derby-druid"
PORTS = {
    "broker": 8282,
    "coordinator": 8281,
    "historical": 8283,
    "middlemanager": 8291,
    "router": 9088,
}
WRONG_PASSWORD = "User authentication failed."


def fail(message):
    print(message, file=sys.stderr)
    sys.exit(1)


def status(namespace, role, auth):
    host = f"{CLUSTER}-{role}-default-headless.{namespace}.svc.cluster.local"
    response = requests.get(
        f"https://{host}:{PORTS[role]}/status", auth=auth, verify=CA, timeout=30
    )
    return response.status_code, response.text


def expect(namespace, role, auth, who, expected, says=None, does_not_say=None):
    code, body = status(namespace, role, auth)
    print(f"{who} on {role}: HTTP {code}")
    if code != expected:
        fail(f"{who} on {role}: HTTP {code}, expected {expected}: {body[:300]!r}")
    if says is not None and says not in body:
        fail(f"{who} on {role}: HTTP {code} does not say {says!r}: {body[:300]!r}")
    if does_not_say is not None and does_not_say in body:
        fail(f"{who} on {role}: HTTP {code} says {does_not_say!r}: {body[:300]!r}")


def logins(namespace):
    for role in PORTS:
        expect(namespace, role, None, "anonymous", 401)
        expect(
            namespace,
            role,
            ("integrationtest", "not-the-password"),
            "integrationtest with a wrong password",
            401,
            says=WRONG_PASSWORD,
        )
        expect(
            namespace,
            role,
            ("nosuchuser", "nosuchuser"),
            "a user the directory does not have",
            401,
            does_not_say=WRONG_PASSWORD,
        )
        # Last, so the refusals above came while the directory answered.
        expect(
            namespace,
            role,
            ("integrationtest", "integrationtest"),
            "integrationtest",
            200,
        )


def refused(namespace, user):
    for role in PORTS:
        expect(namespace, role, (user, user), user, 401, does_not_say=WRONG_PASSWORD)


if __name__ == "__main__":
    namespace, command, *rest = sys.argv[1:]
    if command == "logins":
        logins(namespace)
    elif command == "refused":
        refused(namespace, *rest)
    else:
        fail(f"unknown command {command!r}")
