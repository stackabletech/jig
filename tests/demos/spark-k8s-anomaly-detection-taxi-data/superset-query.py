# Runs inside the Superset node, through `superset-query.sh`, with the admin password on stdin.
# Counts the rows of every dataset on the demo's dashboard through Superset's own Trino database,
# so a wrong Trino password, URL or catalog fails here rather than as an empty chart.
import sys

import requests

password = sys.stdin.readline().rstrip("\n")
base = "http://localhost:8088/api/v1"
session = requests.session()


def call(method, path, **kwargs):
    response = session.request(method, f"{base}/{path}", timeout=120, **kwargs)
    if not response.ok:
        sys.exit(f"{method} {path}: {response.status_code} {response.text[:500]}")
    return response.json()


login = call(
    "POST",
    "security/login",
    json={"username": "admin", "password": password, "provider": "db"},
)
session.headers["Authorization"] = f"Bearer {login['access_token']}"
session.headers["X-CSRFToken"] = call("GET", "security/csrf_token/")["result"]

dashboards = call("GET", "dashboard/")["result"]
if not dashboards:
    sys.exit("Superset has no dashboard")

for dashboard in dashboards:
    datasets = call("GET", f"dashboard/{dashboard['id']}/datasets")["result"]
    if not datasets:
        sys.exit(f"dashboard {dashboard['dashboard_title']!r} has no dataset")
    for dataset in datasets:
        result = call(
            "POST",
            "chart/data",
            json={
                "datasource": {"id": dataset["id"], "type": "table"},
                "queries": [
                    {
                        "metrics": [
                            {
                                "expressionType": "SQL",
                                "sqlExpression": "COUNT(*)",
                                "label": "rows",
                            }
                        ]
                    }
                ],
                "result_format": "json",
                "result_type": "full",
            },
        )
        rows = result["result"][0]["data"][0]["rows"]
        print(f"{rows:>6}  {dashboard['dashboard_title']} / {dataset['table_name']}")
        if rows == 0:
            sys.exit(f"dataset {dataset['table_name']!r} is empty")
