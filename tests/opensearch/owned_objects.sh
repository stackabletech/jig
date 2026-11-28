#!/usr/bin/env bash
# Every object in <namespace> carrying the labels of <selector>, of every kind the API server lists
# in a namespace, as `<Kind>/<name> <uid> <controller owner kind>`, sorted.
#
#     owned_objects.sh <namespace> <selector>
#
# Events and the metrics API are left out: neither is something an operator makes, and pod metrics
# copy the pod's labels and lag behind it.
set -euo pipefail

namespace=$1
selector=$2

kinds=$(kubectl api-resources --verbs=list --namespaced -o name \
  | grep -Ev '^events(\.events\.k8s\.io)?$|\.metrics\.k8s\.io$' \
  | paste -sd, -)

kubectl -n "$namespace" get "$kinds" -l "$selector" --no-headers \
  -o custom-columns='KIND:.kind,NAME:.metadata.name,UID:.metadata.uid,OWNER:.metadata.ownerReferences[?(@.controller==true)].kind' \
  2> >(grep -v 'Endpoints is deprecated' >&2) \
  | awk '{print $1 "/" $2, $3, $4}' \
  | sort
