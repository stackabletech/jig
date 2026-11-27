#!/usr/bin/env python3
"""Druid's own view of a Druid cluster, asked over HTTPS from the `checks` pod.

Every request verifies Druid's certificate against the CA of the `tls` SecretClass, which
checks.yaml mounts. Each subcommand asks once and exits non-zero with the reason, so a `check:`
step does the retrying.

    druid_check.py health      <cluster> <namespace>
    druid_check.py servers     <cluster> <namespace>
    druid_check.py ingest      <cluster> <namespace>
    druid_check.py count       <cluster> <namespace> <rows>
    druid_check.py load-spec   <cluster> <namespace> <key>=<regex>...
"""

import re
import sys
import time
import urllib.parse

import requests

CA = "/stackable/tls/ca.crt"
PORTS = {
    "broker": 8282,
    "coordinator": 8281,
    "historical": 8283,
    "middlemanager": 8291,
    "router": 9088,
}
DATASOURCE = "wikipedia-2015-09-12"
# The quickstart data every Druid image ships under quickstart/tutorial/, read from the
# middle manager's own filesystem.
INGESTION_SPEC = {
    "type": "index_parallel",
    "spec": {
        "ioConfig": {
            "type": "index_parallel",
            "inputSource": {
                "type": "local",
                "baseDir": "quickstart/tutorial/",
                "filter": "wikiticker-2015-09-12-sampled.json.gz",
            },
            "inputFormat": {"type": "json"},
        },
        "tuningConfig": {
            "type": "index_parallel",
            "partitionsSpec": {"type": "dynamic"},
        },
        "dataSchema": {
            "dataSource": DATASOURCE,
            "timestampSpec": {"column": "time", "format": "iso"},
            "dimensionsSpec": {
                "dimensions": [
                    "channel",
                    "cityName",
                    "comment",
                    "countryIsoCode",
                    "countryName",
                    "isAnonymous",
                    "isMinor",
                    "isNew",
                    "isRobot",
                    "isUnpatrolled",
                    "metroCode",
                    "namespace",
                    "page",
                    "regionIsoCode",
                    "regionName",
                    "user",
                    {"type": "long", "name": "delta"},
                    {"type": "long", "name": "added"},
                    {"type": "long", "name": "deleted"},
                ]
            },
            "granularitySpec": {
                "queryGranularity": "none",
                "rollup": False,
                "segmentGranularity": "day",
            },
        },
    },
}


def url(cluster, namespace, role, path):
    host = f"{cluster}-{role}-default-headless.{namespace}.svc.cluster.local"
    return f"https://{host}:{PORTS[role]}{path}"


def fail(message):
    print(message, file=sys.stderr)
    sys.exit(1)


def sql(cluster, namespace, query):
    """Runs `query` through the router, as a client would."""
    response = requests.post(
        url(cluster, namespace, "router", "/druid/v2/sql"),
        json={"query": query},
        verify=CA,
        timeout=30,
    )
    if response.status_code != 200:
        fail(f"{query!r}: HTTP {response.status_code}: {response.text[:500]}")
    return response.json()


def health(cluster, namespace):
    for role in PORTS:
        response = requests.get(
            url(cluster, namespace, role, "/status/health"), verify=CA, timeout=10
        )
        print(f"{role}: HTTP {response.status_code} {response.text!r}")
        if response.status_code != 200 or response.text.strip() != "true":
            fail(f"{role} is not healthy: HTTP {response.status_code} {response.text!r}")


def servers(cluster, namespace):
    # Every process announces itself in ZooKeeper, and the broker answers this from what it
    # discovered there. The coordinator also runs the overlord.
    expected = {
        "broker": 1,
        "coordinator": 1,
        "historical": 1,
        "middle_manager": 1,
        "overlord": 1,
        "router": 1,
    }
    rows = sql(
        cluster,
        namespace,
        "SELECT server_type, COUNT(*) AS n FROM sys.servers GROUP BY server_type",
    )
    found = {row["server_type"]: row["n"] for row in rows}
    print(f"sys.servers: {found}")
    if found != expected:
        fail(f"sys.servers has {found}, expected {expected}")


def ingest(cluster, namespace):
    """Submits the ingestion task and waits for its outcome. Not idempotent, so a `run:` step."""
    response = requests.post(
        url(cluster, namespace, "coordinator", "/druid/indexer/v1/task"),
        json=INGESTION_SPEC,
        verify=CA,
        timeout=30,
    )
    if response.status_code != 200:
        fail(f"submitting the task: HTTP {response.status_code}: {response.text[:500]}")
    task = response.json()["task"]
    print(f"task {task}")
    status_url = url(
        cluster,
        namespace,
        "coordinator",
        f"/druid/indexer/v1/task/{urllib.parse.quote(task, safe='')}/status",
    )
    while True:
        response = requests.get(status_url, verify=CA, timeout=30)
        if response.status_code != 200:
            fail(f"task status: HTTP {response.status_code}: {response.text[:500]}")
        status = response.json()["status"]
        print(f"{status['statusCode']}")
        if status["statusCode"] == "SUCCESS":
            return
        if status["statusCode"] == "FAILED":
            # The message is a Java stack trace; its first line names the cause, and the last line
            # on stderr is what a failed step reports.
            message = status.get("errorMsg") or ""
            print(message)
            fail(f"task {task} failed: {message.splitlines()[0] if message else None}")
        time.sleep(5)


def count(cluster, namespace, rows):
    result = sql(cluster, namespace, f'SELECT COUNT(*) AS n FROM "{DATASOURCE}"')
    print(f"{DATASOURCE}: {result}")
    if result != [{"n": int(rows)}]:
        fail(f"{DATASOURCE} has {result}, expected {rows} rows")


def load_spec(cluster, namespace, claims):
    """Each segment the cluster serves has a loadSpec, where its historical loaded it from,
    matching `claims`."""
    path = f"/druid/coordinator/v1/datasources/{DATASOURCE}/segments?full"
    response = requests.get(
        url(cluster, namespace, "coordinator", path), verify=CA, timeout=30
    )
    if response.status_code != 200:
        fail(f"GET {path}: HTTP {response.status_code}: {response.text[:500]}")
    segments = response.json()
    if not segments:
        fail(f"{DATASOURCE} has no segment served")
    for segment in segments:
        spec = segment["loadSpec"]
        print(f"{segment['identifier']}: {spec}")
        for claim in claims:
            key, pattern = claim.split("=", 1)
            value = str(spec.get(key))
            if not re.fullmatch(pattern, value):
                fail(f"{segment['identifier']}: loadSpec.{key} is {value!r}, expected {pattern!r}")


if __name__ == "__main__":
    command, cluster, namespace, *rest = sys.argv[1:]
    if command == "health":
        health(cluster, namespace)
    elif command == "servers":
        servers(cluster, namespace)
    elif command == "ingest":
        ingest(cluster, namespace)
    elif command == "count":
        count(cluster, namespace, *rest)
    elif command == "load-spec":
        load_spec(cluster, namespace, rest)
    else:
        fail(f"unknown command {command!r}")
