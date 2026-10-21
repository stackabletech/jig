#!/usr/bin/env bash
# Usage: delete_owned_resources.sh <namespace>
#
# Deletes every object the operator applied for test-zk, one at a time, and fails unless each comes
# back with a new UID within 30s. Recreation needs a reconcile triggered by the deletion itself, so
# this fails for any kind the operator applies but does not watch.
#
# Objects are found by the labels the operator puts on everything it applies, so a kind the operator
# starts applying is covered without changing this script. Those labels also appear on objects other
# controllers derive from the operator's, such as the Service the listener-operator creates for the
# role Listener, which is why each match must also have the ZookeeperCluster as its controller owner.
set -euo pipefail

NAMESPACE="$1"
SELECTOR="app.kubernetes.io/instance=test-zk,app.kubernetes.io/managed-by=zookeeper.stackable.tech_zookeepercluster"
# Kinds that never have the ZookeeperCluster as controller owner, skipped so the sweep stays fast.
EXCLUDED='^(pods|persistentvolumeclaims|endpoints|events|secrets)$|^endpointslices\.|^controllerrevisions\.|^events\.'
# The fixture produces well over this many; fewer means the selector has stopped matching.
MIN_DELETED=6

# A reconcile re-applies every object, so one still running, or still due, when an object is deleted
# recreates it whether or not the operator watches its kind. Each deletion therefore starts from a
# quiet operator: every StatefulSet rolled out, then a pause longer than one reconcile.
SETTLE_SECONDS=5
settle() {
  local sts
  for sts in $(kubectl get -n "$NAMESPACE" statefulsets -l "$SELECTOR" -o name); do
    kubectl rollout status -n "$NAMESPACE" "$sts" --timeout=300s >/dev/null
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
TAIL_KINDS="configmaps statefulsets.apps listeners.listeners.stackable.tech"
KINDS=$(kubectl api-resources --verbs=list --namespaced -o name | grep -Ev "$EXCLUDED" | sort)
KINDS="$(grep -Evx "${TAIL_KINDS// /|}" <<<"$KINDS" || true) $TAIL_KINDS"

deleted=0
for kind in $KINDS; do
  for resource in $(kubectl get -n "$NAMESPACE" "$kind" -l "$SELECTOR" -o name 2>/dev/null); do
    owner=$(kubectl get -n "$NAMESPACE" "$resource" \
      -o jsonpath='{.metadata.ownerReferences[?(@.controller==true)].kind}/{.metadata.ownerReferences[?(@.controller==true)].name}' \
      2>/dev/null || true)
    if [[ "$owner" != "ZookeeperCluster/test-zk" ]]; then
      echo "skipping $resource: controller owner is '${owner}', not ZookeeperCluster/test-zk"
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
