#!/bin/sh
# zkCli.sh exits non-zero when the command fails, such as `get` on a missing node.
exec /stackable/zookeeper/bin/zkCli.sh -server localhost:2282 "$@"
