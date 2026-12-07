#!/usr/bin/env python
# Creates a database, a dataset, a chart and a dashboard in Superset, so the DataHub ingestion has
# something to read. A new Superset numbers them from 1, which resource_info.py relies on for the
# chart and the dashboard.
import json
import sys
import time

import requests

BASE = "http://my-superset-node:8088"
SESSION = requests.Session()


def login() -> str:
    # The SupersetCluster reports available before the login endpoint answers.
    for attempt in range(60):
        try:
            response = SESSION.post(
                f"{BASE}/api/v1/security/login",
                json={
                    "username": "admin",
                    "password": "admin",
                    "provider": "db",
                    "refresh": True,
                },
                timeout=10,
            )
            if response.ok:
                return response.json()["access_token"]
        except requests.RequestException:
            pass
        print(f"Superset does not log in yet (attempt {attempt + 1}/60)")
        time.sleep(5)
    sys.exit("Superset never accepted the login")


def create(path: str, body: dict) -> int:
    response = SESSION.post(f"{BASE}{path}", json=body)
    if not response.ok:
        sys.exit(f"POST {path}: HTTP {response.status_code}: {response.text}")
    return response.json()["id"]


def main():
    SESSION.headers["Authorization"] = f"Bearer {login()}"
    SESSION.headers["X-CSRFToken"] = SESSION.get(
        f"{BASE}/api/v1/security/csrf_token/"
    ).json()["result"]
    SESSION.headers["Referer"] = BASE

    # Superset's own metadata database, since any database with a table will do.
    database = create(
        "/api/v1/database/",
        {
            "database_name": "rif-pg",
            "sqlalchemy_uri": "postgresql://superset:superset@postgresql-superset:5432/superset",
            "expose_in_sqllab": True,
        },
    )
    dataset = create(
        "/api/v1/dataset/",
        {"database": database, "schema": "public", "table_name": "logs"},
    )
    chart = create(
        "/api/v1/chart/",
        {
            "slice_name": "rif-test-chart",
            "datasource_id": dataset,
            "datasource_type": "table",
            "viz_type": "table",
            "params": json.dumps(
                {"viz_type": "table", "datasource": f"{dataset}__table"}
            ),
        },
    )
    position = {
        "DASHBOARD_VERSION_KEY": "v2",
        "ROOT_ID": {"type": "ROOT", "id": "ROOT_ID", "children": ["GRID_ID"]},
        "GRID_ID": {
            "type": "GRID",
            "id": "GRID_ID",
            "children": ["CHART-1"],
            "parents": ["ROOT_ID"],
        },
        "CHART-1": {
            "type": "CHART",
            "id": "CHART-1",
            "children": [],
            "parents": ["ROOT_ID", "GRID_ID"],
            "meta": {
                "chartId": chart,
                "width": 4,
                "height": 50,
                "sliceName": "rif-test-chart",
            },
        },
    }
    dashboard = create(
        "/api/v1/dashboard/",
        {
            "dashboard_title": "rif-test-dashboard",
            "published": True,
            "position_json": json.dumps(position),
        },
    )
    print(
        f"database {database}, dataset {dataset}, chart {chart}, dashboard {dashboard}"
    )
    assert (chart, dashboard) == (1, 1), (
        "resource_info.py expects the chart and the dashboard to be 1"
    )


if __name__ == "__main__":
    main()
