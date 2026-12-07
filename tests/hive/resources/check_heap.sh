#!/usr/bin/env bash
# Read the heap flag off the running metastore JVM's command line.
#
# hive.yaml checks that the operator set HADOOP_HEAPSIZE. That passes just as well when the start
# script never turns it into -Xmx, which is up to each Hive version's scripts. The image has no
# jcmd, so the command line is as close to the JVM as a shell gets.
#
# Runs on the host: only the read has to happen inside the pod, so there is nothing to copy in.
set -euo pipefail

NAMESPACE="$1"

# pod:expected_heap_mib pairs, passed in by the scenario from `consts.rolegroups`.
TARGETS=("${@:2}")
if [ ${#TARGETS[@]} -eq 0 ]; then
  echo "[FAIL] no targets given, expected pod:heap_mib pairs after the namespace"
  exit 1
fi

for target in "${TARGETS[@]}"; do
  pod="${target%%:*}"
  expected="${target##*:}"

  # One argument per line, from the process that runs the metastore.
  # shellcheck disable=SC2016 # expanded by the shell in the container
  args=$(kubectl exec -n "$NAMESPACE" "$pod" -c hive -- sh -c '
    for cmdline in /proc/[0-9]*/cmdline; do
      if tr "\0" "\n" < "$cmdline" | grep -qx org.apache.hadoop.hive.metastore.HiveMetaStore; then
        tr "\0" "\n" < "$cmdline"
      fi
    done')
  if [ -z "$args" ]; then
    echo "[FAIL] $pod: no process runs org.apache.hadoop.hive.metastore.HiveMetaStore"
    exit 1
  fi

  # The JVM takes the last -Xmx it is given, so an earlier one is no evidence.
  actual=$(grep -- '^-Xmx' <<< "$args" | tail -n 1 || true)
  if [ "$actual" != "-Xmx${expected}m" ]; then
    echo "[FAIL] $pod: the metastore JVM runs with ${actual:-no -Xmx}, expected -Xmx${expected}m"
    exit 1
  fi

  echo "[OK] $pod: the metastore JVM runs with -Xmx${expected}m"
done
