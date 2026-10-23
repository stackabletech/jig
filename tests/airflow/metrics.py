#!/usr/bin/env python
# Migrated from upstream's `commons/metrics.py`, without its own DAG run: it reads the metrics of the
# run `dag_run.py` already finished, so retrying it triggers nothing.
#
# Usage: metrics.py <airflow version>
import sys

import requests

airflow_version = sys.argv[1]


def metric_value(role, name):
    text = requests.get(f"http://airflow-{role}-default-metrics:9102/metrics", timeout=10).text
    for line in text.splitlines():
        if line.split("{")[0].split(" ")[0] == name:
            return float(line.rsplit(" ", 1)[1])
    sys.exit(f"The {role}'s metrics have no {name}")


expected = [
    ("scheduler", "airflow_scheduler_heartbeat"),
    ("scheduler", "airflow_dagrun_duration_success_example_trigger_target_dag_count"),
]
if airflow_version.startswith("2."):
    expected.append(("webserver", "airflow_task_instance_created_BashOperator"))

for role, name in expected:
    value = metric_value(role, name)
    assert value >= 1, f"The {role}'s {name} is {value}, expected at least 1"
    print(f"{role}: {name} = {value}")
