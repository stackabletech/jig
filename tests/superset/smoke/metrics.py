#!/usr/bin/env python
import requests

# Create and increase the superset_welcome counter
web_ui_response = requests.get("http://superset-node:8088/", timeout=30)
assert web_ui_response.status_code == 200, "Web UI could not be reached successfully."

metrics_response = requests.get("http://superset-node-default-metrics:9102/metrics", timeout=30)
assert metrics_response.status_code == 200, "Metrics could not be retrieved."

assert "superset_welcome" in metrics_response.text, (
    "The metrics do not contain the superset_welcome counter."
)
