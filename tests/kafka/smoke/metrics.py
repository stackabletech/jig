#!/usr/bin/env python
import sys
import logging
import requests

if __name__ == "__main__":
    LOG_LEVEL = "DEBUG"
    logging.basicConfig(
        level=LOG_LEVEL,
        format="%(asctime)s %(levelname)s: %(message)s",
        stream=sys.stdout,
    )

    response = requests.get("http://test-kafka-broker-default-metrics:9606/metrics")

    assert response.status_code == 200, (
        f"Expected HTTP return code 200 from the metrics endpoint but got [{response.status_code}]"
    )

    assert "jmx_scrape_error" in response.text, (
        "Expected metric [jmx_scrape_error] not found"
    )

    # Not upstream's. `jmx_scrape_error` is the exporter's own metric and is there even when no
    # Kafka MBean is exported. This counter is Kafka's, and `round_trip.sh` wrote to the topic.
    in_count = [
        line
        for line in response.text.splitlines()
        if line.startswith('kafka_server_brokertopicmetrics_messagesin_total{topic="smoke"}')
    ]
    assert in_count and float(in_count[0].split()[-1]) > 0, (
        f"Expected messagesin_total for topic [smoke] above 0, got {in_count}"
    )
