#!/usr/bin/env python3
# The broker's JMX exporter answers, and with the exporter's own metrics: an empty 200 is not enough.
import requests

response = requests.get("http://test-kafka-broker-default-metrics:9606/metrics", timeout=10)
assert response.status_code == 200, f"metrics endpoint answered {response.status_code}"
assert "jmx_scrape_error" in response.text, "metric jmx_scrape_error not found"
print("metrics OK")
