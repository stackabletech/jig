#!/usr/bin/env python3
# Usage: rows.py write|read <namespace>
#
# `write` creates a table through the REST server and writes rows to it. `read` reads them back and
# requires every one, so the table's regions have to be open on a region server again, from what
# HBase stored on HDFS.
import base64
import sys

import requests

JSON = {"Accept": "application/json", "Content-Type": "application/json"}
TABLE = "cluster_operation"
ROWS = {f"row-{i}": f"value {i} written before the cluster stopped" for i in range(3)}


def b64(text: str) -> str:
    return base64.b64encode(text.encode()).decode()


def unb64(text: str) -> str:
    return base64.b64decode(text).decode()


def main() -> None:
    command, namespace = sys.argv[1], sys.argv[2]
    rest = (
        "http://test-hbase-restserver-default-0.test-hbase-restserver-default-headless."
        f"{namespace}.svc.cluster.local:8080"
    )
    if command == "write":
        schema = {"name": TABLE, "ColumnSchema": [{"name": "cf"}]}
        response = requests.put(f"{rest}/{TABLE}/schema", json=schema, headers=JSON, timeout=60)
        if response.status_code not in (200, 201):
            sys.exit(f"creating {TABLE} answered {response.status_code}: {response.text}")
        cells = {
            "Row": [
                {"key": b64(key), "Cell": [{"column": b64("cf:value"), "$": b64(value)}]}
                for key, value in ROWS.items()
            ]
        }
        response = requests.put(f"{rest}/{TABLE}/fakerow", json=cells, headers=JSON, timeout=60)
        if response.status_code != 200:
            sys.exit(f"writing to {TABLE} answered {response.status_code}: {response.text}")
        print(f"{len(ROWS)} rows written to {TABLE}")
    elif command == "read":
        response = requests.get(f"{rest}/{TABLE}/*", headers=JSON, timeout=60)
        response.raise_for_status()
        read = {unb64(row["key"]): unb64(row["Cell"][0]["$"]) for row in response.json()["Row"]}
        if read != ROWS:
            sys.exit(f"{TABLE} read back {read}, expected {ROWS}")
        print(f"{len(read)} rows read back from {TABLE}")
    else:
        sys.exit(f"unknown command {command}")


if __name__ == "__main__":
    main()
