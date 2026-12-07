#!/usr/bin/env python
# Usage: resource_info.py <OPA url> <namespace>
#
# <OPA url> is the discovery ConfigMap's. Asks the resource-info-fetcher, through OPA, for every
# resource type of the rego library and compares the whole record with what create_metadata.py
# attached. Each resource carries a combination of metadata no other has, so a wrong URN derivation
# shows up as wrong metadata rather than as an error. The ingestion puts the namespace into every
# URN, as the platform instance.
import hashlib
import json
import sys

import requests

BUSINESS = "urn:li:ownershipType:__system__business_owner"
TECHNICAL = "urn:li:ownershipType:__system__technical_owner"


def container_urn(opa_input: dict) -> str:
    """DataHub's `datahub_guid` of a database or schema: the rule input with `system` renamed to
    `platform`, as compact, key-sorted JSON, MD5-hashed."""
    key = {("platform" if k == "system" else k): v for k, v in opa_input.items()}
    key_json = json.dumps(key, sort_keys=True, separators=(",", ":"))
    return f"urn:li:container:{hashlib.md5(key_json.encode()).hexdigest()}"


def owned_by(type_urn, users=(), groups=()):
    return {type_urn: {"users": sorted(users), "groups": sorted(groups)}}


def record(urn, in_catalog=True, tags=(), domain=None, data_products=(), owners=None):
    """An expected record, in the shape `normalize` produces."""
    return {
        "urn": urn,
        "inCatalog": in_catalog,
        "tags": sorted(tags),
        "domain": domain,
        "dataProducts": sorted(data_products),
        "owners": owners or {},
    }


def normalize(info: dict) -> dict:
    """A record reduced to the URNs it names."""
    return {
        "urn": info["urn"],
        "inCatalog": info["inCatalog"],
        "tags": sorted(tag["urn"] for tag in info["tags"]),
        "domain": info["domain"]["urn"] if info["domain"] else None,
        "dataProducts": sorted(product["urn"] for product in info["dataProducts"]),
        "owners": {
            type_urn: {
                "users": sorted(user["urn"] for user in bucket["users"]),
                "groups": sorted(group["urn"] for group in bucket["groups"]),
            }
            for type_urn, bucket in info["owners"].items()
        },
    }


def cases(namespace: str) -> list:
    trino = f"{namespace}/my-trino"
    kafka = f"{namespace}/test-kafka"
    superset = f"{namespace}/my-superset"
    database = {"system": "trino", "instance": trino, "database": "tpch"}
    schema = {**database, "schema": "sf1"}

    def table(name, schema_name="sf1", **expected):
        return (
            "table",
            {**database, "schema": schema_name, "table": name},
            record(
                f"urn:li:dataset:(urn:li:dataPlatform:trino,{trino}.tpch.{schema_name}.{name},PROD)",
                **expected,
            ),
        )

    def topic(name, **expected):
        return (
            "stream",
            {"system": "kafka", "instance": kafka, "queue": name},
            record(
                f"urn:li:dataset:(urn:li:dataPlatform:kafka,{kafka}.{name},PROD)",
                **expected,
            ),
        )

    platform_owned = owned_by(TECHNICAL, groups=["urn:li:corpGroup:data-platform"])
    superset_item = {"system": "superset", "instance": superset, "id": 1}
    return [
        ("database", database, record(container_urn(database), owners=platform_owned)),
        (
            "schema",
            schema,
            record(
                container_urn(schema),
                owners=owned_by(
                    TECHNICAL,
                    users=["urn:li:corpuser:erin.fischer"],
                    groups=["urn:li:corpGroup:data-platform"],
                ),
            ),
        ),
        table(
            "customer",
            tags=["urn:li:tag:pii"],
            domain="urn:li:domain:sales",
            data_products=["urn:li:dataProduct:order-analytics"],
            owners=owned_by(BUSINESS, groups=["urn:li:corpGroup:sales-analytics"]),
        ),
        table(
            "supplier",
            tags=["urn:li:tag:pii"],
            domain="urn:li:domain:supply-chain",
            data_products=["urn:li:dataProduct:supplier-360"],
            owners=owned_by(BUSINESS, groups=["urn:li:corpGroup:procurement"]),
        ),
        # A reference table: tagged public, no domain, in no data product.
        table("nation", tags=["urn:li:tag:public"], owners=platform_owned),
        # In Trino, but in a schema the ingestion leaves out: DataHub does not know it.
        table("nation", schema_name="tiny", in_catalog=False),
        topic(
            "orders",
            tags=["urn:li:tag:pii"],
            domain="urn:li:domain:sales",
            owners=owned_by(BUSINESS, groups=["urn:li:corpGroup:sales-analytics"]),
        ),
        # Ingested, and left without metadata: known to DataHub, with nothing attached.
        topic("page-views"),
        (
            "dashboard",
            superset_item,
            record(
                f"urn:li:dashboard:(superset,{superset}.1)",
                tags=["urn:li:tag:public"],
                domain="urn:li:domain:supply-chain",
                owners=owned_by(
                    BUSINESS,
                    users=["urn:li:corpuser:carla.nowak"],
                    groups=["urn:li:corpGroup:procurement"],
                ),
            ),
        ),
        (
            "chart",
            superset_item,
            record(f"urn:li:chart:(superset,{superset}.1)", owners=platform_owned),
        ),
    ]


def query(base_url: str, rule: str, opa_input: dict) -> dict:
    response = requests.post(
        f"{base_url.rstrip('/')}/v1/data/test/{rule}",
        # Turns a failed lookup into an error rather than an undefined rule.
        params={"strict-builtin-errors": "true"},
        json={"input": opa_input},
        timeout=30,
    )
    assert response.status_code == 200, (
        f"{rule} {opa_input}: HTTP {response.status_code}: {response.text}"
    )
    body = response.json()
    # The library answers only on a 200 from the fetcher, so a failed lookup leaves the rule undefined.
    assert "result" in body, f"{rule} {opa_input}: no result, the lookup failed: {body}"
    return body["result"]


def main(base_url: str, namespace: str):
    for rule, opa_input, expected in cases(namespace):
        info = query(base_url, rule, opa_input)
        assert normalize(info) == expected, (
            f"{rule} {opa_input}: got {normalize(info)}, expected {expected}"
        )

        # The same URN asked for directly, past the derivation, has to give the same record.
        raw = query(base_url, "rawIdentifier", {"identifier": expected["urn"]})
        assert raw == info, (
            f"{expected['urn']}: rawIdentifier gave {raw}, {rule} gave {info}"
        )
        print(f"{rule} {opa_input}: {normalize(info)}")


if __name__ == "__main__":
    main(*sys.argv[1:])
