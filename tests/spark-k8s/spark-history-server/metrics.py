#!/usr/bin/env python3
# Migrated from the metrics.py of 30-install-test-container.yaml. Upstream passes when the text
# contains `jmx_scrape_error`, which the exporter reports with the value 1 when it cannot read JMX.
# Here the scrape has to have succeeded and the JVM's own metrics have to be there.
import re
import sys

import requests

text = requests.get("http://spark-history-node-default-metrics:18081/metrics", timeout=10).text
scrape_error = re.search(r"^jmx_scrape_error(?:\{[^}]*\})? (\S+)$", text, re.MULTILINE)
if scrape_error is None:
    sys.exit("no jmx_scrape_error metric: this is not the JMX exporter")
if float(scrape_error.group(1)) != 0:
    sys.exit(f"jmx_scrape_error is {scrape_error.group(1)}: the exporter could not read JMX")
if not re.search(r"^jvm_memory_\S+ ", text, re.MULTILINE):
    sys.exit("no jvm_memory_* metric")
print("JMX scraped without error, JVM metrics present")
