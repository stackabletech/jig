#!/usr/bin/env python3
"""Druid through the addresses its Listeners publish, from the `checks` pod.

    access.py <address:port>...

Each address has to answer `/status/health` over HTTPS with a certificate that verifies for that
address, and the first, the router's, has to run a query.
"""

import sys

import requests

CA = "/stackable/tls/ca.crt"


def fail(message):
    print(message, file=sys.stderr)
    sys.exit(1)


addresses = sys.argv[1:]
for address in addresses:
    try:
        response = requests.get(f"https://{address}/status/health", verify=CA, timeout=10)
    except requests.exceptions.RequestException as error:
        fail(f"{address}: {error}")
    print(f"{address}: HTTP {response.status_code} {response.text!r}")
    if response.status_code != 200 or response.text.strip() != "true":
        fail(f"{address}: HTTP {response.status_code} {response.text!r}, expected true")

response = requests.post(
    f"https://{addresses[0]}/druid/v2/sql",
    json={"query": "SELECT COUNT(*) AS n FROM sys.servers"},
    verify=CA,
    timeout=30,
)
print(f"{addresses[0]}: sys.servers: HTTP {response.status_code} {response.text[:200]!r}")
if response.status_code != 200 or response.json() != [{"n": 6}]:
    fail(f"{addresses[0]}: the query got HTTP {response.status_code}: {response.text[:300]!r}, expected six servers")
