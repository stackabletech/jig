#!/usr/bin/env python
# Drive one NiFi node through the reconnect that sets off the controller-service sync bug, or check
# that a reconnect has synchronised the node.
#
#   reconnect.py trigger <namespace> <user> <password>
#   reconnect.py synced <namespace> <user> <password>
#
# `trigger` disconnects the node that is not the cluster coordinator, deletes the child group's
# controller service on it while it is out of the cluster, and asks the coordinator to reconnect
# it. The coordinator then offers the node a flow in which that service is COMPONENT_ADDED, while
# the root group's service with the same identifier is still ENABLED on the node. An unpatched NiFi
# updates the ENABLED service in place and fails the sync with FlowSynchronizationException.
# `trigger` changes the cluster and is not safe to retry.
#
# `synced` passes once every node holds the child group's service with the flow's properties again,
# which a node that rejoined without taking the coordinator's flow would not.
import sys
import time

import requests
import urllib3

NODES = ["test-nifi-node-default-0", "test-nifi-node-default-1"]
CHILD_REQUEST_EXPIRATION = "2 min"

mode, namespace, user, password = sys.argv[1:]

# NiFi's certificate is issued by the secret operator's CA, which this pod does not have.
urllib3.disable_warnings(urllib3.exceptions.InsecureRequestWarning)


def base_url(pod):
    return f"https://{pod}.test-nifi-node-default-headless.{namespace}.svc.cluster.local:8443"


def session(pod):
    response = requests.post(
        f"{base_url(pod)}/nifi-api/access/token",
        data={"username": user, "password": password},
        verify=False,
        timeout=30,
    )
    if response.status_code != 201:
        sys.exit(
            f"[FAIL] no token from {pod}: HTTP {response.status_code}: {response.text.strip()[:200]}"
        )
    s = requests.Session()
    s.verify = False
    s.headers["Authorization"] = f"Bearer {response.text}"
    return s


def call(s, method, pod, path, **kwargs):
    response = s.request(
        method, f"{base_url(pod)}/nifi-api{path}", timeout=30, **kwargs
    )
    if not response.ok:
        sys.exit(
            f"[FAIL] {method} {path} on {pod}: HTTP {response.status_code}: {response.text.strip()[:300]}"
        )
    return response.json() if response.content else None


def child_service(s, pod):
    """The child group's controller service on `pod`, or None."""
    root_id = call(s, "GET", pod, "/process-groups/root")["id"]
    groups = call(s, "GET", pod, f"/process-groups/{root_id}/process-groups")[
        "processGroups"
    ]
    if len(groups) != 1:
        sys.exit(f"[FAIL] {pod} has {len(groups)} child process groups, expected 1")
    services = call(
        s, "GET", pod, f"/flow/process-groups/{groups[0]['id']}/controller-services"
    )
    # The listing includes services inherited from ancestor groups, among them the root's service
    # with the same identifier; only the child group's own one counts.
    own = [
        c
        for c in services["controllerServices"]
        if c["component"]["parentGroupId"] == groups[0]["id"]
    ]
    return own[0] if own else None


def wait_for(description, predicate, seconds):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        if predicate():
            return
        time.sleep(2)
    sys.exit(f"[FAIL] {description} within {seconds}s")


def node_status(s, coordinator, node_id):
    nodes = call(s, "GET", coordinator, "/controller/cluster")["cluster"]["nodes"]
    return next(n["status"] for n in nodes if n["nodeId"] == node_id)


def trigger():
    s = session(NODES[0])
    nodes = call(s, "GET", NODES[0], "/controller/cluster")["cluster"]["nodes"]
    coordinator = next(n for n in nodes if "Cluster Coordinator" in n.get("roles", []))
    victim = next(n for n in nodes if n is not coordinator)
    coordinator_pod = coordinator["address"].split(".")[0]
    victim_pod = victim["address"].split(".")[0]
    print(f"coordinator {coordinator_pod}, reconnecting {victim_pod}")

    s = session(coordinator_pod)
    call(
        s,
        "PUT",
        coordinator_pod,
        f"/controller/cluster/nodes/{victim['nodeId']}",
        json={"node": {"nodeId": victim["nodeId"], "status": "DISCONNECTING"}},
    )
    wait_for(
        f"{victim_pod} DISCONNECTED",
        lambda: node_status(s, coordinator_pod, victim["nodeId"]) == "DISCONNECTED",
        60,
    )
    print(f"{victim_pod} disconnected")

    v = session(victim_pod)
    service = child_service(v, victim_pod)
    if service is None:
        sys.exit(f"[FAIL] {victim_pod} has no child group controller service to delete")
    service_path = f"/controller-services/{service['id']}"
    call(
        v,
        "PUT",
        victim_pod,
        f"{service_path}/run-status",
        json={
            "revision": service["revision"],
            "state": "DISABLED",
            "disconnectedNodeAcknowledged": True,
        },
    )
    wait_for(
        f"{victim_pod}'s child group controller service DISABLED",
        lambda: (
            call(v, "GET", victim_pod, service_path)["component"]["state"] == "DISABLED"
        ),
        30,
    )
    revision = call(v, "GET", victim_pod, service_path)["revision"]
    call(
        v,
        "DELETE",
        victim_pod,
        service_path,
        params={
            "version": revision["version"],
            "clientId": revision.get("clientId", ""),
            "disconnectedNodeAcknowledged": "true",
        },
    )
    if child_service(v, victim_pod) is not None:
        sys.exit(
            f"[FAIL] {victim_pod} still has the child group controller service after deleting it"
        )
    print(f"{victim_pod}: child group controller service deleted")

    call(
        s,
        "PUT",
        coordinator_pod,
        f"/controller/cluster/nodes/{victim['nodeId']}",
        json={"node": {"nodeId": victim["nodeId"], "status": "CONNECTING"}},
    )
    print(f"{victim_pod}: reconnect requested")


def synced():
    for pod in NODES:
        service = child_service(session(pod), pod)
        if service is None:
            sys.exit(f"[FAIL] {pod} has no child group controller service")
        component = service["component"]
        expiration = component["properties"].get("Request Expiration")
        if component["state"] != "ENABLED" or expiration != CHILD_REQUEST_EXPIRATION:
            sys.exit(
                f"[FAIL] {pod}'s child group controller service is {component['state']} with "
                f"Request Expiration {expiration!r}, expected ENABLED with {CHILD_REQUEST_EXPIRATION!r}"
            )
    print(f"[OK] {len(NODES)} nodes hold the child group controller service, ENABLED")


if mode == "trigger":
    trigger()
elif mode == "synced":
    synced()
else:
    sys.exit(f"[FAIL] expected 'trigger' or 'synced', got {mode!r}")
