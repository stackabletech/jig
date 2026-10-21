#!/usr/bin/env bash
# Usage: delete_owned_resources.sh <namespace>
#
# Deletes every object the operator applied for test-nifi, one at a time, and fails unless each
# comes back with a new UID within 30s. Recreation needs a reconcile triggered by the deletion
# itself, so this fails for any kind the operator applies but does not watch.
#
# Objects are found by the labels the operator puts on everything it applies, so a kind the operator
# starts applying is covered without changing this script. Those labels also appear on objects other
# controllers derive from the operator's, such as the Service the listener-operator creates for the
# node Listener, which is why each match must also have the NifiCluster as its controller
# owner.
set -euo pipefail

NAMESPACE="$1"
SELECTOR="app.kubernetes.io/instance=test-nifi,app.kubernetes.io/managed-by=nifi.stackable.tech_nificluster"
# Kinds that never have the NifiCluster as controller owner, skipped so the sweep stays fast.
EXCLUDED='^(pods|persistentvolumeclaims|endpoints|events|secrets)$|^endpointslices\.|^controllerrevisions\.|^events\.'
# Every object the fixture produces; fewer means a kind could not be listed or matched.
MIN_DELETED=8

# A reconcile re-applies every object, so one still running, or still due, when an object is deleted
# recreates it whether or not the operator watches its kind. Each deletion therefore starts from a
# quiet operator: every StatefulSet rolled out, then a pause longer than one reconcile.
SETTLE_SECONDS=5
settle() {
  local sts
  for sts in $(kubectl get -n "$NAMESPACE" statefulsets -l "$SELECTOR" -o name); do
    # A recreated StatefulSet can start one node alone, and its flow election then waits out the
    # five-minute maximum for the other before the node turns ready.
    kubectl rollout status -n "$NAMESPACE" "$sts" --timeout=600s >/dev/null
  done
  sleep "$SETTLE_SECONDS"
}

delete_and_await_recreation() {
  local resource="$1" old_uid new_uid=""
  old_uid=$(kubectl get -n "$NAMESPACE" "$resource" -o jsonpath='{.metadata.uid}')
  kubectl delete -n "$NAMESPACE" "$resource" --wait=false
  for _ in $(seq 1 30); do
    new_uid=$(kubectl get -n "$NAMESPACE" "$resource" -o jsonpath='{.metadata.uid}' 2>/dev/null || true)
    if [[ -n "$new_uid" && "$new_uid" != "$old_uid" ]]; then
      echo "recreated $resource"
      return 0
    fi
    sleep 1
  done
  echo "[ERROR] $resource was not recreated within 30s (old uid $old_uid, now '${new_uid}')" >&2
  return 1
}

# The kinds whose recreation sets off further reconciles go last, so every other kind is judged
# before any of that starts: a recreated ConfigMap makes the restarter roll the StatefulSets, a
# recreated StatefulSet brings new pods, and each StatefulSet status change is a reconcile. `settle`
# waits that out between deletions, but the restarter reacts with a delay it can miss. Listeners
# come last of all, because listener-operator writes a recreated Listener's status and the
# operator reconciles on that.
#
# ServiceAccounts go first of these, directly before StatefulSets. NiFi's pods call the API server
# with a token bound to their ServiceAccount, so deleting it leaves every running pod unable to
# vote while it stays ready, and a restarter roll on such pods deadlocks. Deleting the StatefulSet
# next replaces every pod, so the ConfigMap's restarter roll runs on pods with valid tokens.
TAIL_KINDS="serviceaccounts statefulsets.apps configmaps listeners.listeners.stackable.tech"
KINDS=$(kubectl api-resources --verbs=list --namespaced -o name | grep -Ev "$EXCLUDED" | sort)
KINDS="$(grep -Evx "${TAIL_KINDS// /|}" <<<"$KINDS" || true) $TAIL_KINDS"

deleted=0
for kind in $KINDS; do
  for resource in $(kubectl get -n "$NAMESPACE" "$kind" -l "$SELECTOR" -o name 2>/dev/null); do
    owner=$(kubectl get -n "$NAMESPACE" "$resource" \
      -o jsonpath='{.metadata.ownerReferences[?(@.controller==true)].kind}/{.metadata.ownerReferences[?(@.controller==true)].name}' \
      2>/dev/null || true)
    if [[ "$owner" != "NifiCluster/test-nifi" ]]; then
      echo "skipping $resource: controller owner is '${owner}', not NifiCluster/test-nifi"
      continue
    fi
    settle
    delete_and_await_recreation "$resource"
    deleted=$((deleted + 1))
  done
done

if (( deleted < MIN_DELETED )); then
  echo "[ERROR] only $deleted objects matched $SELECTOR, expected at least $MIN_DELETED" >&2
  exit 1
fi
echo "[SUCCESS] all $deleted objects were recreated"
