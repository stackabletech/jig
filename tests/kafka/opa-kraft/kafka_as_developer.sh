#!/usr/bin/env bash
# Usage: kafka_as_developer.sh <bootstrap> <check> <topic>
#   created <topic>          creating the topic succeeds, or it exists already
#   denied-create <topic>    the authorizer refuses to create the topic
#   denied-delete <topic>    the authorizer refuses to delete the topic
#   round-trip <topic>       a record produced is read back through a consumer group
#   denied-produce <topic>   the authorizer refuses a record for the topic
#
# Runs as the Kerberos principal `developer/access-kafka.<namespace>.svc.cluster.local`, which the
# policy in opa.yaml grants CREATE, DESCRIBE, READ and WRITE on `test-topic` and nothing else.
# A refusal has to be the authorizer's: any other failure, a ticket the KDC never issued included,
# fails the check.
set -euo pipefail

bootstrap=$1
check=$2
topic=$3

namespace=$(cat /var/run/secrets/kubernetes.io/serviceaccount/namespace)
config=/tmp/developer.properties
cat > "$config" <<CONFIG
security.protocol=SASL_SSL
sasl.mechanism=GSSAPI
sasl.kerberos.service.name=kafka
ssl.truststore.type=PEM
ssl.truststore.location=/stackable/tls-ca/ca.crt
sasl.jaas.config=com.sun.security.auth.module.Krb5LoginModule required useKeyTab=true storeKey=true keyTab="/stackable/kerberos/keytab" principal="developer/access-kafka.$namespace.svc.cluster.local@CLUSTER.LOCAL";
CONFIG

bin=/stackable/kafka/bin

# Passes when the command fails and says the authorizer refused it.
denied() {
  local out
  if out=$("$@" 2>&1); then
    echo "$out" | tail -5
    echo "allowed, expected a refusal by the authorizer" >&2
    exit 1
  fi
  if ! grep --quiet --ignore-case "authorization failed" <<<"$out"; then
    echo "$out" | tail -10
    echo "failed, but not with an authorization error" >&2
    exit 1
  fi
}

case $check in
  created)
    "$bin/kafka-topics.sh" --bootstrap-server "$bootstrap" --command-config "$config" \
      --create --if-not-exists --topic "$topic"
    ;;
  denied-create)
    denied "$bin/kafka-topics.sh" --bootstrap-server "$bootstrap" --command-config "$config" \
      --create --topic "$topic"
    ;;
  denied-delete)
    denied "$bin/kafka-topics.sh" --bootstrap-server "$bootstrap" --command-config "$config" \
      --delete --topic "$topic"
    ;;
  round-trip)
    record="opa-kraft-$RANDOM-$RANDOM"
    echo "$record" | "$bin/kafka-console-producer.sh" --bootstrap-server "$bootstrap" \
      --producer.config "$config" --topic "$topic"
    # A new group per call, so the record is found from the beginning whatever ran before.
    received=$("$bin/kafka-console-consumer.sh" --bootstrap-server "$bootstrap" \
      --consumer.config "$config" --group "opa-kraft-$RANDOM" --topic "$topic" \
      --from-beginning --max-messages 1000 --timeout-ms 30000 2>/dev/null || true)
    if ! grep --quiet --line-regexp --fixed-strings -- "$record" <<<"$received"; then
      echo "record $record not read back; got:" >&2
      echo "$received" | tail -5 >&2
      exit 1
    fi
    ;;
  denied-produce)
    # The console producer logs a failed send and can still exit 0, so the error decides here.
    out=$(echo refused | "$bin/kafka-console-producer.sh" --bootstrap-server "$bootstrap" \
      --producer.config "$config" --topic "$topic" --producer-property max.block.ms=20000 2>&1 || true)
    if ! grep --quiet --ignore-case "authorization failed" <<<"$out"; then
      echo "$out" | tail -10
      echo "no authorization error for a record to $topic" >&2
      exit 1
    fi
    ;;
  *)
    echo "unknown check: $check" >&2
    exit 2
    ;;
esac
