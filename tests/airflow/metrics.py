#!/usr/bin/env python
# Migrated from upstream's `commons/metrics.py`, without its own DAG run: it reads the metrics of a
# run the case already finished, so retrying it triggers nothing.
#
# Usage: metrics.py [<dag id> [<role>:<metric>]...]
#
# The DAG defaults to the one `dag_run.py` runs. Each `<role>:<metric>` has to be at least 1 too.
import sys

import requests


def metric_value(role, name):
    text = requests.get(f"http://airflow-{role}-default-metrics:9102/metrics", timeout=10).text
    for line in text.splitlines():
        if line.split("{")[0].split(" ")[0] == name:
            return float(line.rsplit(" ", 1)[1])
    sys.exit(f"The {role}'s metrics have no {name}")


dag_id = sys.argv[1] if len(sys.argv) > 1 else "example_trigger_target_dag"
expected = [
    ("scheduler", "airflow_scheduler_heartbeat"),
    ("scheduler", f"airflow_dagrun_duration_success_{dag_id}_count"),
] + [tuple(arg.split(":", 1)) for arg in sys.argv[2:]]

for role, name in expected:
    value = metric_value(role, name)
    assert value >= 1, f"The {role}'s {name} is {value}, expected at least 1"
    print(f"{role}: {name} = {value}")
