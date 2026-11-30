#!/bin/sh
# Exits 0 when the root holds exactly $1 znodes the operator created, `/znode-<uuid>`.
# zkCli logs to stdout too, so the listing is the line in brackets.
set -u
found=$(/stackable/zookeeper/bin/zkCli.sh -server localhost:2282 ls / 2>/dev/null | grep '^\[' | tail -1 | tr ',[] ' '\n' | grep -c '^znode-')
echo "$found operator znodes under /, expected $1"
[ "$found" -eq "$1" ]
