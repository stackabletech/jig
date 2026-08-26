#!/bin/sh
# Copied into the pod and run there by a `program:` step. Its own file, so it is editable and
# checkable rather than a string inside YAML.
set -eu
echo "running inside $(hostname)"
test -f /config/greeting || { echo "the ConfigMap is not mounted"; exit 1; }
echo "greeting says: $(cat /config/greeting)"
