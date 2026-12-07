#!/usr/bin/env python3
"""Azure Blob Storage's own view of a container, asked from the `checks` pod with the account key.

Requests are signed with Shared Key, the scheme the Azure SDK uses with an account key, and verify
the server's certificate against the CA of the `tls` SecretClass. Each subcommand asks once and
exits non-zero with the reason, so a `check:` step does the retrying.

    azure_check.py <endpoint> <account> <key> create <container>
    azure_check.py <endpoint> <account> <key> segments <container> <opensearch-url> <user> <password> <index>

<endpoint> is the account's blob endpoint, such as https://azurite:10000/devstoreaccount1.
`create` creates <container> and passes if it exists already.
`segments` asks OpenSearch for <index>'s UUID and which of its primaries hold documents, and wants a
non-empty Lucene segment file in the container for each of those, found by the UUID. A commit point,
`segments_N`, does not count: every shard uploads one when it is created, documents or not.
"""

import base64
import hashlib
import hmac
import re
import sys
import xml.etree.ElementTree as ET
from email.utils import formatdate
from urllib.parse import parse_qsl, urlsplit

import requests

CA = "/stackable/tls/ca.crt"
VERSION = "2021-08-06"


def call(endpoint, account, key, method, path, query):
    url = f"{endpoint}/{path}"
    headers = {"x-ms-date": formatdate(usegmt=True), "x-ms-version": VERSION}
    request = requests.Request(method, url, params=query, headers=headers).prepare()
    split = urlsplit(request.url)
    canonical_headers = "".join(f"{k}:{v}\n" for k, v in sorted(headers.items()))
    # The account comes first, then the path, which on an emulator starts with the account again.
    canonical_resource = f"/{account}{split.path}" + "".join(
        f"\n{k.lower()}:{v}" for k, v in sorted(parse_qsl(split.query))
    )
    content_length = request.headers.get("Content-Length", "")
    string_to_sign = (
        f"{method}\n\n\n{'' if content_length == '0' else content_length}\n\n\n\n\n\n\n\n\n"
        + canonical_headers
        + canonical_resource
    )
    signature = base64.b64encode(
        hmac.new(
            base64.b64decode(key), string_to_sign.encode(), hashlib.sha256
        ).digest()
    ).decode()
    request.headers["Authorization"] = f"SharedKey {account}:{signature}"
    return requests.Session().send(request, verify=CA, timeout=30)


def create(endpoint, account, key, container):
    response = call(endpoint, account, key, "PUT", container, {"restype": "container"})
    if response.status_code not in (201, 409):
        sys.exit(
            f"creating {container} answered {response.status_code}: {response.text[:500]}"
        )
    print(f"container {container}: {response.status_code}")


def blobs(endpoint, account, key, container):
    marker = None
    while True:
        query = {"restype": "container", "comp": "list"}
        if marker:
            query["marker"] = marker
        response = call(endpoint, account, key, "GET", container, query)
        if response.status_code != 200:
            sys.exit(
                f"listing {container} answered {response.status_code}: {response.text[:500]}"
            )
        root = ET.fromstring(response.content)
        for blob in root.iter("Blob"):
            yield blob.findtext("Name"), int(blob.findtext("Properties/Content-Length"))
        marker = root.findtext("NextMarker")
        if not marker:
            return


def opensearch(url, user, password, path):
    response = requests.get(
        f"{url}{path}", auth=(user, password), verify=CA, timeout=30
    )
    if response.status_code != 200:
        sys.exit(
            f"GET {response.url} answered {response.status_code}: {response.text[:500]}"
        )
    return response.json()


def segments(endpoint, account, key, container, url, user, password, index):
    uuid = opensearch(url, user, password, f"/{index}/_settings")[index]["settings"][
        "index"
    ]["uuid"]
    copies = opensearch(
        url, user, password, f"/_cat/shards/{index}?format=json&h=shard,prirep,docs"
    )
    holding = sorted(
        {
            int(c["shard"])
            for c in copies
            if c["prirep"] == "p" and int(c["docs"] or 0) > 0
        }
    )
    if not holding:
        sys.exit(f"no primary of {index} holds a document: {copies}")
    found = {}
    for name, size in blobs(endpoint, account, key, container):
        segment = re.search(rf"/{uuid}/(\d+)/segments/data/_[^/]+$", name)
        if segment and size > 0:
            found.setdefault(int(segment.group(1)), []).append(name)
    missing = [shard for shard in holding if shard not in found]
    if missing:
        sys.exit(
            f"no segment file of {index} ({uuid}) in {container} for shards {missing}, which hold documents; found {found}"
        )
    print(
        f"segment files of {index} ({uuid}) in {container}: { {s: len(n) for s, n in sorted(found.items())} }"
    )


if __name__ == "__main__":
    endpoint, account, key, command, *args = sys.argv[1:]
    {"create": create, "segments": segments}[command](endpoint, account, key, *args)
