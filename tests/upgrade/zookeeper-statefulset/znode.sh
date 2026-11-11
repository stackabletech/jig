#!/usr/bin/env bash
# Usage: znode.sh write|read <host:port>
#
# Runs inside a zookeeper container. `write` before the upgrade and `read` after it say the
# StatefulSet kept its PersistentVolume, which a StatefulSet recreated under another name would not.
set -uo pipefail

MODE="$1"
SERVER="$2"
ZNODE="/written-before-the-upgrade"
VALUE="kept"

zk() {
  /stackable/zookeeper/bin/zkCli.sh -server "${SERVER}" "$@" 2>&1
}

case "${MODE}" in
  write)
    zk delete "${ZNODE}" >/dev/null 2>&1
    if ! output=$(zk create "${ZNODE}" "${VALUE}"); then
      echo "[ERROR] could not create ${ZNODE}"
      echo "${output}"
      exit 1
    fi
    echo "[SUCCESS] wrote ${ZNODE}"
    ;;
  read)
    if ! output=$(zk get "${ZNODE}"); then
      echo "[ERROR] ${ZNODE} is gone after the upgrade, so the StatefulSet or its volume was replaced"
      echo "${output}"
      exit 1
    fi
    if ! grep -qxF "${VALUE}" <<<"${output}"; then
      echo "[ERROR] ${ZNODE} survived but its value did not: expected '${VALUE}'"
      echo "${output}"
      exit 1
    fi
    echo "[SUCCESS] ${ZNODE} survived the upgrade"
    ;;
  *)
    echo "usage: $0 write|read <host:port>"
    exit 2
    ;;
esac
