#!/usr/bin/env python
# Runs in the Spark Connect server's container. Asks the running application which values its
# configOverrides ended up as, and the JVM what it was started with.
import json
import os
import sys
import urllib.request

UI = "http://localhost:4040"


def get(path):
    with urllib.request.urlopen(f"{UI}{path}", timeout=10) as response:
        return response.read().decode()


app = json.loads(get("/api/v1/applications"))[0]["id"]
properties = dict(json.loads(get(f"/api/v1/applications/{app}/environment"))["sparkProperties"])

failures = []
for key, value in {
    "spark.driver.cores": "3",
    "spark.ui.prometheus.enabled": "false",
    "spark.executor.instances": "3",
    "spark.executor.memoryOverhead": "1m",
}.items():
    if properties.get(key) != value:
        failures.append(f"{key} is {properties.get(key)!r}, expected {value!r}")

# With the endpoint off, the UI answers the path with an HTML page rather than Prometheus text.
executor_metrics = get("/metrics/executors/prometheus")
if "metrics_executor_" in executor_metrics:
    failures.append("/metrics/executors/prometheus serves executor metrics, although spark.ui.prometheus.enabled is false")

jvms = []
for pid in filter(str.isdigit, os.listdir("/proc")):
    try:
        with open(f"/proc/{pid}/cmdline", "rb") as file:
            cmdline = [arg.decode() for arg in file.read().split(b"\0") if arg]
    except OSError:
        continue
    if cmdline and cmdline[0].endswith("/java"):
        jvms.append(cmdline)
if len(jvms) != 1:
    failures.append(f"expected one JVM in the container, found {len(jvms)}")
elif "-Dmy.custom.jvm.arg=customValue" not in jvms[0]:
    failures.append(f"the server JVM was started without -Dmy.custom.jvm.arg=customValue: {jvms[0]}")

if failures:
    sys.exit("; ".join(failures))
print(f"Application {app} runs with every override")
