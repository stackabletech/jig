#!/usr/bin/env python3
"""Druid's own view of a Druid cluster, asked from the `checks` pod.

Every request verifies Druid's certificate against the CA mounted at /stackable/tls, which is
the `tls` SecretClass's in checks.yaml. Each subcommand asks once and exits non-zero with the
reason, so a `check:` step does the retrying. `<cluster>` is the DruidCluster's name, or
`<name>/<rolegroup>` to reach every role through a rolegroup other than `default`.

Options go before the subcommand:

    --tls server|mutual|none     how Druid serves its API: HTTPS, HTTPS requiring the client
                                 certificate mounted next to the CA, or plain HTTP on the
                                 plaintext ports. `server` without the option.
    --user <name> --password <password> | --password-file <path>
                                 basic authentication

    druid_check.py health      <cluster> <namespace>
    druid_check.py servers     <cluster> <namespace>
    druid_check.py ingest      <cluster> <namespace> [<s3 uri>]
    druid_check.py refused     <cluster> <namespace> <s3 uri> <reason>
    druid_check.py count       <cluster> <namespace> <rows>
    druid_check.py jvm         <cluster> <namespace> <role> <key>=<value>...
    druid_check.py load-spec   <cluster> <namespace> <key>=<regex>...
"""

import argparse
import re
import sys
import time
import urllib.parse

import requests

CA = "/stackable/tls/ca.crt"
CLIENT_CERT = ("/stackable/tls/tls.crt", "/stackable/tls/tls.key")
TLS_PORTS = {
    "broker": 8282,
    "coordinator": 8281,
    "historical": 8283,
    "middlemanager": 8291,
    "router": 9088,
}
PLAINTEXT_PORTS = {
    "broker": 8082,
    "coordinator": 8081,
    "historical": 8083,
    "middlemanager": 8091,
    "router": 8888,
}
PORTS = TLS_PORTS
SCHEME = "https"
SESSION = requests.Session()
SESSION.verify = CA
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
    name, _, rolegroup = cluster.partition("/")
    host = (
        f"{name}-{role}-{rolegroup or 'default'}-headless.{namespace}.svc.cluster.local"
    )
    return f"{SCHEME}://{host}:{PORTS[role]}{path}"


def fail(message):
    print(message, file=sys.stderr)
    sys.exit(1)


def sql(cluster, namespace, query):
    """Runs `query` through the router, as a client would."""
    response = SESSION.post(
        url(cluster, namespace, "router", "/druid/v2/sql"),
        json={"query": query},
        timeout=30,
    )
    if response.status_code != 200:
        fail(f"{query!r}: HTTP {response.status_code}: {response.text[:500]}")
    return response.json()


def health(cluster, namespace):
    for role in PORTS:
        response = SESSION.get(
            url(cluster, namespace, role, "/status/health"), timeout=10
        )
        print(f"{role}: HTTP {response.status_code} {response.text!r}")
        if response.status_code != 200 or response.text.strip() != "true":
            fail(
                f"{role} is not healthy: HTTP {response.status_code} {response.text!r}"
            )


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
    rows = sql(cluster, namespace, "SELECT server_type, host FROM sys.servers")
    found = {}
    for row in rows:
        print(f"sys.servers: {row['server_type']} on {row['host']}")
        found[row["server_type"]] = found.get(row["server_type"], 0) + 1
    if found != expected:
        fail(f"sys.servers has {found}, expected {expected}")
    # Only the rolegroup's own pods, none left over from another.
    _, _, rolegroup = cluster.partition("/")
    for row in rows:
        if f"-{rolegroup or 'default'}-0." not in row["host"]:
            fail(
                f"sys.servers has a {row['server_type']} on {row['host']}, "
                f"outside rolegroup {rolegroup or 'default'}"
            )


def spec(uri):
    """The ingestion spec, reading `uri` through Druid's `s3` input source when one is given."""
    if uri is None:
        return INGESTION_SPEC
    io_config = dict(
        INGESTION_SPEC["spec"]["ioConfig"], inputSource={"type": "s3", "uris": [uri]}
    )
    return {**INGESTION_SPEC, "spec": dict(INGESTION_SPEC["spec"], ioConfig=io_config)}


def submit(cluster, namespace, uri):
    return SESSION.post(
        url(cluster, namespace, "coordinator", "/druid/indexer/v1/task"),
        json=spec(uri),
        timeout=30,
    )


def ingest(cluster, namespace, uri=None):
    """Submits the ingestion task and waits for its outcome. Not idempotent, so a `run:` step."""
    response = submit(cluster, namespace, uri)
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
        response = SESSION.get(status_url, timeout=30)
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


def refused(cluster, namespace, uri, reason):
    """The overlord refuses the task outright, with `reason` in its answer."""
    response = submit(cluster, namespace, uri)
    print(f"HTTP {response.status_code}: {response.text[:500]}")
    if response.status_code == 200:
        fail(f"the task was accepted as {response.json()['task']}, expected a refusal")
    if reason not in response.text:
        fail(
            f"HTTP {response.status_code} does not say {reason!r}: {response.text[:500]}"
        )


def count(cluster, namespace, rows):
    result = sql(cluster, namespace, f'SELECT COUNT(*) AS n FROM "{DATASOURCE}"')
    print(f"{DATASOURCE}: {result}")
    if result != [{"n": int(rows)}]:
        fail(f"{DATASOURCE} has {result}, expected {rows} rows")


def jvm(cluster, namespace, role, claims):
    """What one process reports about itself: `heap` and `direct` are its JVM's maximum heap and
    direct memory in MiB, any other key a runtime property it loaded."""
    status = get(cluster, namespace, role, "/status")
    properties = get(cluster, namespace, role, "/status/properties")
    memory = {
        "heap": status["memory"]["maxMemory"] / 1024 / 1024,
        "direct": status["memory"]["directMemory"] / 1024 / 1024,
    }
    print(f"{role}: heap {memory['heap']} MiB, direct memory {memory['direct']} MiB")
    for claim in claims:
        key, expected = claim.split("=", 1)
        if key in memory:
            actual, matches = memory[key], memory[key] == float(expected)
        else:
            actual = properties.get(key)
            matches = actual == expected
        print(f"{role}: {key} = {actual!r}")
        if not matches:
            fail(f"{role}: {key} is {actual!r}, expected {expected!r}")


def get(cluster, namespace, role, path):
    response = SESSION.get(url(cluster, namespace, role, path), timeout=30)
    if response.status_code != 200:
        fail(f"{role} GET {path}: HTTP {response.status_code}: {response.text[:500]}")
    return response.json()


def load_spec(cluster, namespace, claims):
    """Each segment the cluster serves has a loadSpec, where its historical loaded it from,
    matching `claims`."""
    path = f"/druid/coordinator/v1/datasources/{DATASOURCE}/segments?full"
    response = SESSION.get(url(cluster, namespace, "coordinator", path), timeout=30)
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
                fail(
                    f"{segment['identifier']}: loadSpec.{key} is {value!r}, expected {pattern!r}"
                )


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--tls", choices=["server", "mutual", "none"], default="server")
    parser.add_argument("--user")
    parser.add_argument("--password")
    parser.add_argument("--password-file")
    options, arguments = parser.parse_known_args()
    if options.tls == "none":
        PORTS, SCHEME = PLAINTEXT_PORTS, "http"
    elif options.tls == "mutual":
        SESSION.cert = CLIENT_CERT
    if options.password_file:
        with open(options.password_file) as password:
            options.password = password.read()
    if options.user:
        SESSION.auth = (options.user, options.password)
    command, cluster, namespace, *rest = arguments
    if command == "health":
        health(cluster, namespace)
    elif command == "servers":
        servers(cluster, namespace)
    elif command == "ingest":
        ingest(cluster, namespace, *rest)
    elif command == "refused":
        refused(cluster, namespace, *rest)
    elif command == "count":
        count(cluster, namespace, *rest)
    elif command == "jvm":
        jvm(cluster, namespace, rest[0], rest[1:])
    elif command == "load-spec":
        load_spec(cluster, namespace, rest)
    else:
        fail(f"unknown command {command!r}")
