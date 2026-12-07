#!/usr/bin/env python3
"""Which clients each Druid process answers under one `tls_mode`, asked from this case's `checks` pod.

    tls_check.py <tls_mode> <namespace> <router address>

/stackable/tls holds Druid's CA and a client certificate from Druid's SecretClass,
/stackable/other-tls the same from the `tls` SecretClass, which Druid does not trust.
`<router address>` is `DRUID_ROUTER` from the discovery ConfigMap. It and the broker's and
coordinator's Listener Services are checked like the processes, on the one port they serve.

A refusal passes only for the reason it names, and only after the same process answered the client
it should answer, so a process that is down or unreachable fails the check rather than passing it.
"""

import sys

import requests

CLUSTER = "derby-druid"
# The TLS port, then the plaintext one.
PORTS = {
    "broker": (8282, 8082),
    "coordinator": (8281, 8081),
    "historical": (8283, 8083),
    "middlemanager": (8291, 8091),
    "router": (9088, 8888),
}
DRUID = "/stackable/tls"
OTHER = "/stackable/other-tls"


def fail(message):
    print(message, file=sys.stderr)
    sys.exit(1)


def answers(who, url, **options):
    try:
        response = requests.get(url, timeout=10, **options)
    except requests.exceptions.RequestException as error:
        fail(f"{who}: {url} did not answer: {error}")
    print(f"{who}: {url}: HTTP {response.status_code} {response.text!r}")
    if response.status_code != 200 or response.text.strip() != "true":
        fail(
            f"{who}: {url} answered HTTP {response.status_code} {response.text!r}, expected true"
        )


def refuses(who, url, client, reason, evidence, **options):
    """`evidence` is a list of strings, one of which the error has to contain."""
    try:
        response = requests.get(url, timeout=10, **options)
    except requests.exceptions.RequestException as error:
        if not any(text in str(error) for text in evidence):
            fail(
                f"{who}: {client} at {url} was refused, but not because {reason}: {error}"
            )
        print(f"{who}: {client} at {url} refused, {reason}: {error}")
        return
    fail(
        f"{who}: {client} at {url} got HTTP {response.status_code}, expected a refusal because {reason}"
    )


def closed(who, host, port):
    refuses(
        who,
        f"http://{host}:{port}/status/health",
        "a client of the port the mode does not serve",
        "nothing listens there",
        ["[Errno 111] Connection refused"],
    )


def check(mode, who, host, tls_port, plaintext_port=None):
    """`plaintext_port` None checks the one port the mode serves, at `tls_port`."""
    served = tls_port if plaintext_port is None else plaintext_port
    https = f"https://{host}:{tls_port}/status/health"
    if mode == "no-tls":
        answers(who, f"http://{host}:{served}/status/health")
        refuses(
            who,
            f"https://{host}:{served}/status/health",
            "a TLS client",
            "the port does not speak TLS",
            ["WRONG_VERSION_NUMBER"],
            verify=f"{DRUID}/ca.crt",
        )
        if plaintext_port is not None:
            closed(who, host, tls_port)
        return
    if mode == "internal-and-server-tls":
        answers(who, https, verify=f"{DRUID}/ca.crt")
        refuses(
            who,
            https,
            "a client trusting another CA",
            "the certificate does not verify",
            ["CERTIFICATE_VERIFY_FAILED"],
            verify=f"{OTHER}/ca.crt",
        )
    elif mode == "internal-and-server-tls-and-tls-client-auth":
        answers(
            who,
            https,
            verify=f"{DRUID}/ca.crt",
            cert=(f"{DRUID}/tls.crt", f"{DRUID}/tls.key"),
        )
        refuses(
            who,
            https,
            "a client without a certificate",
            "it sent no certificate",
            ["TLSV13_ALERT_CERTIFICATE_REQUIRED"],
            verify=f"{DRUID}/ca.crt",
        )
        refuses(
            who,
            https,
            "a client with a certificate from another CA",
            "Druid does not trust its certificate",
            ["SSLV3_ALERT_CERTIFICATE_UNKNOWN"],
            verify=f"{DRUID}/ca.crt",
            cert=(f"{OTHER}/tls.crt", f"{OTHER}/tls.key"),
        )
    else:
        fail(f"unknown tls_mode {mode!r}")
    # Jetty answers plain HTTP on its TLS port with a TLS alert record, 0x15 0x03 0x03, where the
    # status line belongs.
    refuses(
        who,
        f"http://{host}:{tls_port}/status/health",
        "a plaintext client",
        "the port speaks TLS",
        ["BadStatusLine('\\x15\\x03\\x03"],
    )
    if plaintext_port is not None:
        closed(who, host, plaintext_port)


if __name__ == "__main__":
    mode, namespace, router = sys.argv[1:]
    for role, (tls_port, plaintext_port) in PORTS.items():
        host = f"{CLUSTER}-{role}-default-headless.{namespace}.svc.cluster.local"
        check(mode, role, host, tls_port, plaintext_port)
    # The Services of the role Listeners, which have only the port the mode serves.
    for role in ["broker", "coordinator"]:
        port = PORTS[role][1 if mode == "no-tls" else 0]
        check(
            mode,
            f"{role} Listener",
            f"{CLUSTER}-{role}.{namespace}.svc.cluster.local",
            port,
        )
    host, port = router.rsplit(":", 1)
    check(mode, "discovered router", host, port)
