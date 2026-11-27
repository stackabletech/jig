#!/usr/bin/env python
# Usage: config_overrides.py <OPA url>
#
# <OPA url> is the discovery ConfigMap's. Checks that the running server took the overridden
# config.json, not only that the operator wrote it: the bundle polling delays and the label as OPA
# reports its own configuration, and `default_decision` by asking the default decision endpoint,
# which without it answers 404.
import sys

import requests


def main(base_url: str):
    base_url = base_url.rstrip("/")

    response = requests.get(f"{base_url}/v1/config", timeout=10)
    response.raise_for_status()
    config = response.json()["result"]
    polling = config["bundles"]["stackable"]["polling"]
    assert polling == {"min_delay_seconds": 3, "max_delay_seconds": 5}, (
        f"OPA polls with {polling}, expected min 3 (role) and max 5 (rolegroup over role)"
    )
    assert config["labels"].get("rolegroup") == "default", f"OPA reports labels {config['labels']}"
    assert config["default_decision"] == "test/hello", (
        f"OPA reports default_decision {config.get('default_decision')!r}"
    )
    print(f"polling: {polling}, labels: {config['labels']}")

    # The default decision endpoint takes the whole body as input and answers with the bare value.
    # Without `default_decision` it asks `system.main`, which this bundle does not define: 404.
    response = requests.post(base_url, json={"greeting": "hello"}, timeout=10)
    assert response.status_code == 200, f"default decision: HTTP {response.status_code}: {response.text}"
    assert response.json() is True, f"default decision: {response.text}"
    print(f"default decision: {response.text.strip()}")

    # Undefined for any other input, which an unconditional rule would answer `true` to.
    response = requests.post(base_url, json={"greeting": "bye"}, timeout=10)
    assert response.status_code == 404, f"default decision for bye: HTTP {response.status_code}: {response.text}"
    print("default decision for bye: HTTP 404")

if __name__ == "__main__":
    main(*sys.argv[1:])
