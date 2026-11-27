#!/usr/bin/env bash
# Usage: kcat_as_developer.sh <bootstrap> <check> <topic>
#   round-trip       a record produced is read back through a new consumer group
#   refused-plain    the brokers refuse SASL PLAIN, as a listener offering only GSSAPI does
#
# kcat, as upstream, where the other Kerberos cases use the Kafka tools: with an external bootstrap
# ListenerClass the bootstrap address is the node's IP, and the Java client asks the KDC for a ticket
# to `kafka/<the name the IP resolves back to>`, a principal nobody has. librdkafka asks for
# `kafka/<IP>`, which the bootstrap Listener's keytab holds.
#
# Runs as `developer/access-kafka.<namespace>.svc.cluster.local@$KERBEROS_REALM` from
# kerberos-client.yaml.
set -euo pipefail

bootstrap=$1
check=$2
topic=$3

namespace=$(cat /var/run/secrets/kubernetes.io/serviceaccount/namespace)
config=/tmp/kcat.conf
cat > "$config" <<CONFIG
metadata.broker.list=$bootstrap
security.protocol=SASL_SSL
ssl.ca.location=/stackable/tls-ca/ca.crt
sasl.mechanism=GSSAPI
sasl.kerberos.service.name=kafka
sasl.kerberos.keytab=/stackable/kerberos/keytab
sasl.kerberos.principal=developer/access-kafka.$namespace.svc.cluster.local@$KERBEROS_REALM
CONFIG

case $check in
  round-trip)
    record="developer-$RANDOM-$RANDOM"
    if ! out=$(echo "$record" | kcat -F "$config" -P -t "$topic" 2>&1); then
      echo "$out" | tail -20
      # kcat ends on "All broker connections are down"; its first error names the cause.
      echo "producing failed: $(grep --max-count 1 '^% ERROR' <<<"$out")" >&2
      exit 1
    fi
    # A new group per call, so the record is found from the beginning whatever ran before.
    received=$(kcat -F "$config" -X auto.offset.reset=beginning -G "developer-$RANDOM" -o stored -e "$topic" 2>&1)
    if ! grep --quiet --line-regexp --fixed-strings -- "$record" <<<"$received"; then
      echo "record $record not read back; got:" >&2
      echo "$received" | tail -20 >&2
      exit 1
    fi
    ;;
  refused-plain)
    out=$(timeout 30 kcat -F "$config" -X sasl.mechanism=PLAIN -X sasl.username=developer -X sasl.password=developer -L -t "$topic" 2>&1) \
      && { echo "$out" | tail -5; echo "accepted SASL PLAIN" >&2; exit 1; }
    if ! grep --quiet "Unsupported SASL mechanism" <<<"$out" || ! grep --quiet "supported mechanisms: GSSAPI" <<<"$out"; then
      echo "$out" | tail -10
      echo "failed, but not because the brokers offer only GSSAPI" >&2
      exit 1
    fi
    ;;
  *)
    echo "unknown check: $check" >&2
    exit 2
    ;;
esac
