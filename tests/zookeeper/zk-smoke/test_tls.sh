#!/usr/bin/env bash
# Usage: test_tls.sh <namespace> <client-port>
#
# Runs inside the zookeeper container. Three connections, and the third is the only negative
# security assertion in the whole ZooKeeper suite:
#
#   1. a plaintext client connects — still true with TLS on, because the operator sets
#      client.portUnification=true, so the secure port accepts both
#   2. a client presenting the server_tls keystore connects
#   3. a client presenting the *quorum* keystore is rejected. That keystore is for server-to-server
#      traffic; if it authenticated a client, the client-auth configuration would be doing nothing.
#
# Ported from zookeeper-operator tests/templates/kuttl/smoke/test_tls.sh.j2. Two changes: the port
# was the only templated value, so it is an argument and this is a plain script you can read and
# run by hand; and zkCli's output is kept rather than sent to /dev/null, because in a pod it is the
# only evidence of why a connection did the wrong thing.

# No -e: the checks below are explicit, and one of them expects a non-zero exit.
set -uo pipefail

NAMESPACE="$1"
PORT="$2"
SERVER="test-zk-server.${NAMESPACE}.svc.cluster.local:${PORT}"

# The runtime copy, not the ConfigMap: the keystore passwords are written in at startup.
ZOO_CFG=/stackable/rwconfig/zoo.cfg

# Anything inherited from the environment would quietly change what is being tested.
unset QUORUM_STORE_SECRET CLIENT_STORE_SECRET CLIENT_JVMFLAGS

connect() {
  /stackable/zookeeper/bin/zkCli.sh -server "${SERVER}" ls / 2>&1
}

password_for() {
  grep "^${1}=" "${ZOO_CFG}" | cut -d= -f2
}

# Client flags for a given keystore directory. Both stores in these directories share one password.
client_flags() {
  local dir="$1" secret="$2"
  echo "-Dzookeeper.authProvider.x509=org.apache.zookeeper.server.auth.X509AuthenticationProvider
-Dzookeeper.clientCnxnSocket=org.apache.zookeeper.ClientCnxnSocketNetty
-Dzookeeper.client.secure=true
-Dzookeeper.ssl.keyStore.location=${dir}/keystore.p12
-Dzookeeper.ssl.keyStore.password=${secret}
-Dzookeeper.ssl.trustStore.location=${dir}/truststore.p12
-Dzookeeper.ssl.trustStore.password=${secret}"
}

echo "Testing TLS against ${SERVER}"

if ! output=$(connect); then
  echo "[ERROR] plaintext client connection failed"
  echo "${output}"
  exit 1
fi
echo "[SUCCESS] plaintext client connection established"

# secret-operator generates these keystores with an empty password, so there is no
# ssl.keyStore.password line to read and empty is the right answer. Read it anyway in case that
# changes, and say which case we are in rather than leaving it implicit.
STORE_SECRET="$(password_for ssl.keyStore.password)"
if [[ -z "${STORE_SECRET}" ]]; then
  echo "note: no ssl.keyStore.password in ${ZOO_CFG}, using an empty keystore password"
fi

# This connection is the control for the one after it. If a valid client certificate is accepted
# with these flags, then the same flags failing with only the certificate swapped can be attributed
# to the certificate — which is the whole claim. Upstream had no such control: it read the password
# with a grep that silently returns empty, so a future non-empty password would break both
# connections and the negative check would still report success.
CLIENT_STORE_SECRET="${STORE_SECRET}"
export CLIENT_JVMFLAGS
CLIENT_JVMFLAGS="$(client_flags /stackable/server_tls "${CLIENT_STORE_SECRET}")"
if ! output=$(connect); then
  echo "[ERROR] client connection with the server_tls certificate failed"
  echo "${output}"
  exit 1
fi
echo "[SUCCESS] client connection with the server_tls certificate established"

# Same flags, same password, quorum certificate instead. The quorum keystore is for
# server-to-server traffic; if it authenticated a client, client auth would be doing nothing.
QUORUM_STORE_SECRET="$(password_for ssl.quorum.keyStore.password)"
CLIENT_JVMFLAGS="$(client_flags /stackable/quorum_tls "${QUORUM_STORE_SECRET:-${STORE_SECRET}}")"
if output=$(connect); then
  echo "[ERROR] a client presenting the quorum certificate was accepted; it must be rejected"
  echo "${output}"
  exit 1
fi
echo "[SUCCESS] client presenting the quorum certificate was rejected"

echo "All TLS tests passed"
