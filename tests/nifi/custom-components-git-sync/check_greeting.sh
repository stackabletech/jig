#!/bin/sh
# Ask each NiFi node for its greeting. Only a node that loaded both git-synced processors answers
# HELLO!: Greet writes "Hello!", Shout turns it upper case.
#
#   check_greeting.sh <namespace> <node>...
set -eu
namespace=$1
shift
for node in "$@"; do
  url="http://$node.test-nifi-node-default-headless.$namespace.svc.cluster.local:8090/greeting"
  answer=$(curl --silent --show-error --max-time 10 "$url") || exit 1
  if [ "$answer" != "HELLO!" ]; then
    echo "[FAIL] $node answered '$answer', expected HELLO!" >&2
    exit 1
  fi
  echo "[OK] $node: $answer"
done
