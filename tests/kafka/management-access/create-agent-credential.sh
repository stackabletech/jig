#!/usr/bin/env bash
# Usage: create-agent-credential.sh <namespace>
#
# A client CA the brokers trust, and a certificate for the topic agent signed by it, as a user would
# provide them: the CA goes into the Secret the SecretClass reads, the agent's certificate into the
# Secret `managementAccess.authentication.userProvided.tls.secretName` names.
set -euo pipefail

namespace=$1
dir=$(mktemp -d)
trap 'rm -r "$dir"' EXIT

printf "basicConstraints=CA:FALSE\nextendedKeyUsage=clientAuth\n" > "$dir/extensions.cnf"
openssl req -x509 -newkey rsa:2048 -nodes -days 30 \
  -subj "/CN=Test client CA" \
  -addext "basicConstraints=critical,CA:TRUE" \
  -addext "keyUsage=critical,keyCertSign,cRLSign" \
  -keyout "$dir/ca.key" -out "$dir/ca.crt" 2>/dev/null
openssl req -newkey rsa:2048 -nodes \
  -subj "/CN=kafka-agent" \
  -keyout "$dir/tls.key" -out "$dir/tls.csr" 2>/dev/null
openssl x509 -req -days 30 -in "$dir/tls.csr" \
  -CA "$dir/ca.crt" -CAkey "$dir/ca.key" -CAcreateserial \
  -extfile "$dir/extensions.cnf" \
  -out "$dir/tls.crt" 2>/dev/null

kubectl create secret generic client-auth-ca --namespace "$namespace" \
  --from-file=ca.crt="$dir/ca.crt" --from-file=ca.key="$dir/ca.key"
kubectl create secret tls kafka-agent-credential --namespace "$namespace" \
  --cert="$dir/tls.crt" --key="$dir/tls.key"
