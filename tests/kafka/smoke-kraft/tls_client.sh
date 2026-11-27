#!/usr/bin/env bash
# Usage: tls_client.sh <bootstrap> <check>
#   round-trip               with the client certificate, a record is written and read back
#   refused-without-cert     a TLS client without a certificate is refused
#   refused-untrusted-cert   a certificate the client-auth CA did not sign is refused
#   refused-wrong-host       a broker reached by IP address fails the client's hostname check
#
# A refusal has to be the TLS handshake's. Upstream's checks pass on any failure, and its wrong-host
# check connects to a port nothing listens on, which fails whether or not the hostname is verified.
set -euo pipefail

bootstrap=$1
check=$2

tls=/stackable/client-tls
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
bin=/stackable/kafka/bin

config() {
  local keystore=$1
  cat <<CONFIG
security.protocol=SSL
ssl.truststore.location=$tls/truststore.p12
ssl.truststore.password=
default.api.timeout.ms=20000
request.timeout.ms=10000
CONFIG
  if [[ -n $keystore ]]; then
    printf 'ssl.keystore.location=%s\nssl.keystore.password=%s\n' "$keystore" "${2:-}"
  fi
}

# Passes when the command fails in the TLS handshake.
refused() {
  local out
  if out=$("$@" 2>&1); then
    echo "$out" | tail -5
    echo "accepted, expected a failed TLS handshake" >&2
    exit 1
  fi
  if ! grep --quiet --ignore-case -e "SSL handshake failed" -e "SslAuthenticationException" <<<"$out"; then
    echo "$out" | tail -10
    echo "failed, but not in the TLS handshake" >&2
    exit 1
  fi
}

first_host=${bootstrap%%,*}

case $check in
  round-trip)
    config "$tls/keystore.p12" > "$dir/client.properties"
    topic=smoke-kraft
    record="smoke-kraft-$RANDOM-$RANDOM"
    "$bin/kafka-topics.sh" --bootstrap-server "$bootstrap" --command-config "$dir/client.properties" \
      --create --if-not-exists --topic "$topic"
    echo "$record" | "$bin/kafka-console-producer.sh" --bootstrap-server "$bootstrap" \
      --producer.config "$dir/client.properties" --topic "$topic"
    # By partition rather than by group: a group needs __consumer_offsets, whose default replication
    # factor of 3 the single-replica role groups cannot meet.
    read_back=$("$bin/kafka-console-consumer.sh" --bootstrap-server "$bootstrap" \
      --consumer.config "$dir/client.properties" --topic "$topic" --partition 0 --offset earliest \
      --max-messages 1000 --timeout-ms 20000 2>/dev/null || true)
    if ! grep --quiet --line-regexp --fixed-strings -- "$record" <<<"$read_back"; then
      echo "record $record not read back" >&2
      exit 1
    fi
    ;;
  refused-without-cert)
    config "" > "$dir/client.properties"
    refused "$bin/kafka-topics.sh" --bootstrap-server "$bootstrap" --command-config "$dir/client.properties" --list
    ;;
  refused-untrusted-cert)
    keytool -genkeypair -alias client -keyalg RSA -keysize 2048 -dname "CN=untrusted" -validity 2 \
      -storetype PKCS12 -keystore "$dir/untrusted.p12" -storepass changeit -keypass changeit >/dev/null 2>&1
    config "$dir/untrusted.p12" changeit > "$dir/client.properties"
    refused "$bin/kafka-topics.sh" --bootstrap-server "$bootstrap" --command-config "$dir/client.properties" --list
    ;;
  refused-wrong-host)
    config "$tls/keystore.p12" > "$dir/client.properties"
    host=${first_host%:*}
    port=${first_host##*:}
    ip=$(getent ahostsv4 "$host" | awk 'NR == 1 { print $1 }')
    [[ -n $ip ]] || { echo "cannot resolve $host" >&2; exit 1; }
    refused "$bin/kafka-topics.sh" --bootstrap-server "$ip:$port" --command-config "$dir/client.properties" --list
    ;;
  *)
    echo "unknown check: $check" >&2
    exit 2
    ;;
esac
