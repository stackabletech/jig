#!/usr/bin/env python3
# Migrated from 40-install-test-container.yaml. The server's and the executors' Prometheus endpoints
# answer through the metrics Service and carry a metric each that only a live Spark exports.
import sys
import logging
import requests

if __name__ == "__main__":
    LOG_LEVEL = "DEBUG"  # if args.debug else 'INFO'
    logging.basicConfig(
        level=LOG_LEVEL,
        format="%(asctime)s %(levelname)s: %(message)s",
        stream=sys.stdout,
    )

    response = requests.get("http://spark-connect-server-metrics:4040/metrics/prometheus")

    assert response.status_code == 200, (
        f"Expected HTTP return code 200 from the server metrics endpoint but got [{response.status_code}]"
    )

    assert "BlockManager_memory_remainingOnHeapMem_MB_Value" in response.text, (
        "Expected metric [BlockManager_memory_remainingOnHeapMem_MB_Value] not found"
    )

    response = requests.get("http://spark-connect-server-metrics:4040/metrics/executors/prometheus")

    assert response.status_code == 200, (
        f"Expected HTTP return code 200 from the executor metrics endpoint but got [{response.status_code}]"
    )

    assert "metrics_executor_memoryUsed_bytes" in response.text, (
        "Expected metric [metrics_executor_memoryUsed_bytes] not found"
    )
