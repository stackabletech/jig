#!/usr/bin/env python
"""Check that Trino accepts the connections it should and refuses the ones it should not.

Adapted from trino-operator's `check-tls.py`, with three changes.

The mode is an argument rather than a JSON file the test templates and copies into the pod, which
removes a file, a `kubectl cp` and a second place for the dimensions to be spelled out.

**Plaintext is probed** when TLS is on. Upstream never tries it, so nothing in the suite notices
that turning on `serverSecretClass` leaves Trino's HTTP connector running: measured on a real
cluster, `client_security=tls` still answers queries unencrypted on 8080. That is reported rather
than asserted — see the notes on each mode below.

And a failure says which check failed and what it expected, rather than raising the generic
`Exception("Could connect with wrong certificate")` from inside a try block.
"""

import argparse
import sys

import trino

COORDINATOR = "trino-coordinator-default-headless.{namespace}.svc.cluster.local"
TRUSTED_CA = "/stackable/trusted/ca.crt"  # mounted by secret-operator
UNTRUSTED_CA = "/stackable/untrusted-cert.crt"  # a CA that signed nothing here
QUERY = "SHOW CATALOGS"


def plain(host, user="admin"):
    return trino.dbapi.connect(host=host, port=8080, user=user, http_scheme="http")


def secure(host, verify, user="admin", password=None):
    auth = trino.auth.BasicAuthentication(user, password) if password else None
    return trino.dbapi.connect(
        host=host, port=8443, user=user, http_scheme="https", verify=verify, auth=auth
    )


def must_work(what, conn):
    try:
        conn.cursor().execute(QUERY)
    except Exception as e:  # noqa: BLE001 — the point is to report whatever went wrong
        fail(f"{what}: expected the query to succeed, got {type(e).__name__}: {e}")
    print(f"[OK] {what}")


def observe(what, conn):
    """Print what happens without deciding whether it is allowed.

    For a behaviour that is real, unasserted and someone else's call: asserting the current state
    would pin something we think is wrong, and asserting the opposite would ship a red test.
    """
    try:
        conn.cursor().execute(QUERY)
        print(f"[NOTE] {what} SUCCEEDED — the connector is open")
    except Exception as e:  # noqa: BLE001
        print(f"[NOTE] {what} was refused ({type(e).__name__})")


def must_fail(what, conn, expected):
    try:
        conn.cursor().execute(QUERY)
    except expected:
        print(f"[OK] {what} was refused")
        return
    except Exception as e:  # noqa: BLE001
        # Refused, but not the way we predicted. Worth distinguishing: the check still holds, and a
        # changed exception type is a thing to know rather than a failure.
        print(f"[OK] {what} was refused, though as {type(e).__name__} rather than {expected.__name__}")
        return
    fail(f"{what}: this SUCCEEDED and must not have")


def fail(message):
    print(f"[FAIL] {message}")
    sys.exit(1)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("-n", "--namespace", required=True)
    parser.add_argument(
        "-m",
        "--mode",
        required=True,
        choices=["none", "tls", "tls_auth"],
        help="the client_security dimension for this combination",
    )
    args = parser.parse_args()
    host = COORDINATOR.format(namespace=args.namespace)

    if args.mode == "none":
        must_work("plaintext on 8080", plain(host))
        print("Nothing to refuse: this combination has no TLS.")
        return

    if args.mode == "tls":
        must_work("https with the real CA", secure(host, TRUSTED_CA))
        must_fail(
            "https with an untrusted CA",
            secure(host, UNTRUSTED_CA),
            trino.exceptions.TrinoConnectionError,
        )
        # Measured 2026-08-15: this succeeds. Turning on server TLS does not turn off Trino's HTTP
        # connector, so the coordinator answers unencrypted queries on 8080 to anything that can
        # reach its pod IP — and neither Service publishes 8080, nor does the pod list it in
        # containerPorts, so nothing in the Kubernetes objects hints at it. Reported, not asserted:
        # whether the operator should set `http-server.http.enabled=false` is a product decision.
        observe("plaintext on 8080", plain(host))
        return

    # With authentication on, Trino refuses to authenticate over HTTP at all — 403 "Authentication
    # over HTTP is not enabled", even with correct credentials. That is the invariant worth pinning:
    # the plaintext connector being open is only tolerable while it cannot reach data.
    must_fail(
        "a query over plaintext 8080",
        plain(host),
        trino.exceptions.HttpError,
    )

    must_work("https with the right password", secure(host, TRUSTED_CA, password="admin"))
    must_fail(
        "https with an untrusted CA",
        secure(host, UNTRUSTED_CA, password="admin"),
        trino.exceptions.TrinoConnectionError,
    )
    must_fail(
        "https with the wrong password",
        secure(host, TRUSTED_CA, password="wrong"),
        trino.exceptions.HttpError,
    )
    must_fail(
        "https as an unknown user",
        secure(host, TRUSTED_CA, user="nobody", password="wrong"),
        trino.exceptions.HttpError,
    )


if __name__ == "__main__":
    main()
    print("All TLS checks passed.")
