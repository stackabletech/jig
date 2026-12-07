#!/usr/bin/env python3
"""Asks the Vector aggregator and the agent of the automatic-log-config pod what they have seen.

test_log_aggregation.py events     every `filtered*` transform but `filteredInvalidEvents` has
                                   passed an event on, and that one none
test_log_aggregation.py rollover   the agent has read twice the size at which the operator's
                                   log4j2 config rolls the file over
"""

import json
import subprocess
import sys


def components(host):
    response = subprocess.run(
        [
            "grpcurl",
            "-plaintext",
            "-d",
            '{"limit": 100}',
            host,
            "vector.observability.v1.ObservabilityService/GetComponents",
        ],
        capture_output=True,
        text=True,
        check=True,
        timeout=20,
    )
    return json.loads(response.stdout).get("components", [])


def events():
    transforms = [
        c
        for c in components("opensearch-vector-aggregator:8686")
        if c.get("componentType") == "COMPONENT_TYPE_TRANSFORM"
    ]
    assert transforms, "No transform components found"
    for transform in transforms:
        sent = transform["metrics"]["sentEventsTotal"]
        name = transform["componentId"]
        print(f"{name}: {sent}")
        if name == "filteredInvalidEvents":
            assert sent is None or int(sent) == 0, "Invalid log events were sent."
        elif name.startswith("filtered"):
            assert sent is not None and int(sent) > 0, (
                f'No events were sent in "{name}".'
            )


def rollover():
    # The operator rolls the file over at 5 MB. The first rollover needs permission to rename the
    # file, the second also to delete the one renamed before.
    expected = 2 * 5_500_000
    sources = {
        c["componentId"]: c
        for c in components("opensearch-nodes-automatic-vector:8686")
        if c.get("componentType") == "COMPONENT_TYPE_SOURCE"
    }
    assert "files_opensearch_server" in sources, (
        f"no source files_opensearch_server in {sorted(sources)}"
    )
    received = int(
        sources["files_opensearch_server"]["metrics"]["receivedBytesTotal"] or 0
    )
    assert received >= expected, (
        f"the log file has not rolled over twice yet: {received:,d} of {expected:,d} bytes read"
    )
    print(f"{received:,d} bytes read from opensearch_server.json")


if __name__ == "__main__":
    {"events": events, "rollover": rollover}[sys.argv[1]]()
