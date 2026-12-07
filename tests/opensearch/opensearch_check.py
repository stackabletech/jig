#!/usr/bin/env python3
"""OpenSearch's own view of an OpenSearch cluster, asked over its REST API from the `checks` pod.

Every HTTPS request verifies OpenSearch's certificate and hostname against the CA of the `tls`
SecretClass, which checks.yaml mounts. Each subcommand asks once and exits non-zero with the
reason, so a `check:` step does the retrying. A user of `-` sends no credentials.

    opensearch_check.py <url> request <user> <password> <method> <path> <status> [<text>]
    opensearch_check.py <url> send    <user> <password> <method> <path> <json>
    opensearch_check.py <url> nodes   <user> <password> <name-prefix>=<roles>...
    opensearch_check.py <url> write   <user> <password> <index>
    opensearch_check.py <url> search  <user> <password> <index>
    opensearch_check.py <url> shards  <user> <password> <index> <name-prefix>
    opensearch_check.py <url> metric  <user> <password> <path> <name>{<label>="<value>",...} <value>

`request` passes when the answer has <status> and, if given, its body contains <text>.
`send` sends <json> and passes on any 2xx answer.
`nodes` wants the cluster green, every node named <name-prefix>-* after one of the prefixes given
and with that prefix's roles as `_cat/nodes` abbreviates them, such as `m` for cluster_manager and
`dir` for data, ingest and remote_cluster_client, and at least one node per prefix. It does not
count the nodes.
`metric` reads the Prometheus text at <path>, refuses a line that is neither a comment nor a
sample, and wants exactly one sample of <name> carrying the labels given, with <value>.
`write` creates <index> with four shards and one replica and writes the documents `search` looks
for. `shards` wants every copy of every shard of <index> started on a node named <name-prefix>-*.
"""

import json
import re
import sys

import requests

CA = "/stackable/tls/ca.crt"


def call(url, user, password, method, path, body=None, ndjson=False):
    auth = None if user == "-" else (user, password)
    headers = {"Content-Type": "application/x-ndjson" if ndjson else "application/json"}
    data = body if ndjson or body is None else json.dumps(body)
    return requests.request(
        method, url + path, auth=auth, data=data, headers=headers, verify=CA, timeout=30
    )


def ok(response):
    if response.status_code >= 300:
        sys.exit(
            f"{response.request.method} {response.url} answered "
            f"{response.status_code}: {response.text[:500]}"
        )
    return response.json()


def request(url, user, password, method, path, status, text=None):
    response = call(url, user, password, method, path)
    print(f"{method} {path} as {user}: {response.status_code} {response.text[:300]}")
    if response.status_code != int(status):
        sys.exit(f"expected {status}, got {response.status_code}")
    if text is not None and text not in response.text:
        sys.exit(f"expected the body to contain {text!r}")


def send(url, user, password, method, path, body):
    print(ok(call(url, user, password, method, path, json.loads(body))))


def nodes(url, user, password, *expected):
    health = ok(call(url, user, password, "GET", "/_cluster/health"))
    if health["status"] != "green":
        sys.exit(f"cluster is {health['status']}, not green")
    listed = ok(
        call(url, user, password, "GET", "/_cat/nodes?format=json&h=name,node.role")
    )
    wanted = dict(e.split("=", 1) for e in expected)
    roles = {}
    for node in listed:
        prefix = next((p for p in wanted if node["name"].startswith(p + "-")), None)
        if prefix is None:
            sys.exit(
                f"node {node['name']} matches no expected prefix in {sorted(wanted)}"
            )
        if node["node.role"] != wanted[prefix]:
            sys.exit(
                f"node {node['name']} has roles {node['node.role']!r}, expected {wanted[prefix]!r}"
            )
        roles[node["name"]] = node["node.role"]
    for prefix in wanted:
        if not any(name.startswith(prefix + "-") for name in roles):
            sys.exit(f"no node named {prefix}-* joined the cluster: {sorted(roles)}")
    print(f"green, nodes: {roles}")


def write(url, user, password, index):
    settings = {"settings": {"index": {"number_of_shards": 4, "number_of_replicas": 1}}}
    ok(call(url, user, password, "PUT", f"/{index}", settings))
    movie = {"title": "Moneyball", "director": "Bennett Miller", "year": "2011"}
    ok(call(url, user, password, "PUT", f"/{index}/_doc/1?refresh=true", movie))
    bulk = "".join(
        json.dumps(line) + "\n"
        for line in [
            {"index": {"_index": index, "_id": "2"}},
            {"title": "Interstellar", "director": "Christopher Nolan", "year": "2014"},
            {"create": {"_index": index, "_id": "3"}},
            {"title": "Star Trek Beyond", "director": "Justin Lin", "year": "2015"},
            {"update": {"_index": index, "_id": "3"}},
            {"doc": {"year": "2016"}},
        ]
    )
    result = ok(
        call(url, user, password, "POST", "/_bulk?refresh=true", bulk, ndjson=True)
    )
    if result["errors"]:
        sys.exit(f"bulk request failed: {result}")
    print(f"wrote 3 documents to {index}")


def search(url, user, password, index):
    query = {
        "query": {"multi_match": {"query": "miller", "fields": ["title^2", "director"]}}
    }
    hits = ok(call(url, user, password, "POST", f"/{index}/_search", query))["hits"][
        "hits"
    ]
    if [hit["_id"] for hit in hits] != ["1"]:
        sys.exit(f"searching for 'miller' found {hits}, expected document 1 only")
    updated = ok(call(url, user, password, "GET", f"/{index}/_doc/3"))["_source"]
    if updated["year"] != "2016":
        sys.exit(f"document 3 is {updated}, the bulk update to 2016 is missing")
    print("'miller' finds Moneyball, and the bulk update of document 3 is there")


def shards(url, user, password, index, prefix):
    listed = ok(
        call(
            url,
            user,
            password,
            "GET",
            f"/_cat/shards/{index}?format=json&h=shard,prirep,state,node",
        )
    )
    if len(listed) != 8:
        sys.exit(
            f"{index} has {len(listed)} shard copies, expected 4 primaries and 4 replicas: {listed}"
        )
    for copy in listed:
        if copy["state"] != "STARTED" or not (copy["node"] or "").startswith(
            prefix + "-"
        ):
            sys.exit(f"shard copy {copy} is not started on a {prefix}-* node")
    print(
        f"all 8 shard copies of {index} started on {sorted({c['node'] for c in listed})}"
    )


def metric(url, user, password, path, selector, value):
    wanted = re.fullmatch(r"([a-zA-Z_:][a-zA-Z0-9_:]*)(?:\{(.*)\})?", selector)
    name, labels = (
        wanted.group(1),
        dict(re.findall(r'(\w+)="([^"]*)"', wanted.group(2) or "")),
    )
    response = call(url, user, password, "GET", path)
    if response.status_code != 200:
        sys.exit(
            f"GET {response.url} answered {response.status_code}: {response.text[:500]}"
        )
    samples = []
    for line in response.text.splitlines():
        sample = re.fullmatch(r"([a-zA-Z_:][a-zA-Z0-9_:]*)(?:\{(.*)\})? (\S+)", line)
        if not sample and line and not line.startswith("#"):
            sys.exit(
                f"{response.url} has a line that is neither a comment nor a sample: {line!r}"
            )
        if sample and sample.group(1) == name:
            sample_labels = dict(re.findall(r'(\w+)="([^"]*)"', sample.group(2) or ""))
            if labels.items() <= sample_labels.items():
                samples.append((sample_labels, float(sample.group(3))))
    if len(samples) != 1:
        sys.exit(
            f"{len(samples)} samples of {selector} in {response.url}, expected one: {samples}"
        )
    if samples[0][1] != float(value):
        sys.exit(f"{selector} is {samples[0][1]} in {response.url}, expected {value}")
    print(f"{selector} is {value} in {response.url}")


if __name__ == "__main__":
    url, command, *args = sys.argv[1:]
    {
        "request": request,
        "send": send,
        "nodes": nodes,
        "write": write,
        "search": search,
        "shards": shards,
        "metric": metric,
    }[command](url, *args)
