#!/usr/bin/env bash
# Usage: test_heap.sh
#
# Runs inside the zookeeper container. Two claims, and the second is the one that matters:
#
#   1. the operator computed the heap correctly and put it in the environment
#   2. the JVM is actually running with it
#
# Upstream checks only the first. An operator that computed 409 perfectly and then failed to pass it
# to Java — a renamed variable, a start script that stopped reading it — passes that check while
# ZooKeeper runs on whatever default the JVM picked.

set -uo pipefail

# 0.5Gi * 1024 -> 512Mebi * 0.8 -> 409
EXPECTED_HEAP=409

if [[ ${ZK_SERVER_HEAP:-} == "$EXPECTED_HEAP" ]]; then
  echo "[SUCCESS] ZK_SERVER_HEAP set to $EXPECTED_HEAP"
else
  echo "[ERROR] ZK_SERVER_HEAP not set or set with wrong value: ${ZK_SERVER_HEAP:-<unset>}"
  exit 1
fi

# The JVM's own view, via the jmx exporter the cluster already runs. Reported in bytes and in
# scientific notation, hence awk rather than bash arithmetic.
ACTUAL_BYTES=$(curl -s localhost:9505/metrics \
  | awk -F' ' '/^jvm_memory_max_bytes.area="heap"/ {printf "%.0f", $2}')

if [[ -z "${ACTUAL_BYTES}" ]]; then
  echo "[ERROR] no jvm_memory_max_bytes{area=\"heap\"} on localhost:9505/metrics"
  echo "        cannot tell whether the JVM took the heap setting"
  exit 1
fi

ACTUAL_MIB=$((ACTUAL_BYTES / 1024 / 1024))

# Not equality: the JVM rounds the max heap up to a region boundary, so -Xmx409m reports 410 MiB.
# A percent of slack absorbs that while still catching the failure this exists for, where the JVM
# never saw the setting and runs on a default that is nowhere near.
LOWER=$((EXPECTED_HEAP - EXPECTED_HEAP / 100))
UPPER=$((EXPECTED_HEAP + EXPECTED_HEAP / 100 + 1))

if (( ACTUAL_MIB < LOWER || ACTUAL_MIB > UPPER )); then
  echo "[ERROR] the JVM is running with ${ACTUAL_MIB}MiB of heap, expected about ${EXPECTED_HEAP}MiB"
  echo "        ZK_SERVER_HEAP is correct, so the operator computed it and the JVM did not get it"
  exit 1
fi
echo "[SUCCESS] the JVM is running with ${ACTUAL_MIB}MiB of heap"

echo "[SUCCESS] All heap settings tests successful!"
