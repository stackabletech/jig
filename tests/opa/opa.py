#!/usr/bin/env python
# Usage:
#   opa.py decide <OPA url> <OPA version> <allowed user> <denied user>
#   opa.py metrics <metrics url>
#
# <OPA url> is the discovery ConfigMap's. `decide` asks `data.test.allow` for both users and checks
# the answers, and that the server runs the given OPA version. `metrics` checks a bundle has been
# loaded. An https URL is verified against the SecretClass CA mounted at /tls.
import sys

import requests

CA = "/tls/ca.crt"


def verify(url: str):
    return CA if url.startswith("https://") else False


def decide(base_url: str, version: str, allowed: str, denied: str):
    url = f"{base_url.rstrip('/')}/v1/data/test/allow"
    for user, expected in [(allowed, True), (denied, False)]:
        response = requests.post(
            url,
            params={"provenance": "true"},
            json={"input": {"user": user}},
            verify=verify(url),
            timeout=10,
        )
        response.raise_for_status()
        body = response.json()
        # Before the first bundle is loaded the rule is undefined, and OPA leaves `result` out.
        assert "result" in body, f"no decision for {user}, is the bundle loaded? {body}"
        assert body["result"] is expected, (
            f"{user}: got {body['result']!r}, expected {expected!r}"
        )
        # Stackable's build reports `<version>-stackable<release>`.
        running = body["provenance"]["version"]
        assert running.split("-")[0] == version, (
            f"OPA reports version {running}, expected {version}"
        )
        print(f"{user}: allow = {expected}")


def metrics(url: str):
    response = requests.get(url, verify=verify(url), timeout=10)
    response.raise_for_status()
    assert "bundle_loaded_counter" in response.text, f"no bundle_loaded_counter in {url}"
    print(f"{url}: bundle_loaded_counter present")


if __name__ == "__main__":
    command, *args = sys.argv[1:]
    {"decide": decide, "metrics": metrics}[command](*args)
