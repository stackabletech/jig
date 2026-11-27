#!/usr/bin/env bash
# Usage: tls_client.sh <bootstrap> <check>
#   round-trip                 with the client certificate, a record is written and read back
#   refused-without-cert       a TLS client without a certificate is refused
#   refused-untrusted-cert     a certificate from a CA named like the client-auth CA is refused
#   refused-wrong-host         a broker reached by IP address fails the client's hostname check
#   refused-untrusted-server   a client trusting only a CA named like the brokers' does not trust them
#
# Runs in tls-client.yaml, whose truststore holds the CA of the brokers' client listener.
# A refusal has to be the one the check names: the brokers' alert for a client certificate, the
# client's hostname or certificate path check for the brokers. Any other TLS failure, such as a
# client that does not trust the brokers where it should, fails the check. Upstream's checks pass on
# any failure.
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

# Usage: refused <pattern> <command>...
# Passes when the command fails and its output matches the extended regular expression.
refused() {
  local pattern=$1 out
  shift
  if out=$("$@" 2>&1); then
    echo "$out" | tail -5
    echo "accepted, expected a TLS handshake failing with: $pattern" >&2
    exit 1
  fi
  if ! grep --quiet --extended-regexp -- "$pattern" <<<"$out"; then
    echo "$out" | grep --extended-regexp -e "Caused by" -e "Received fatal alert" -e "Error" | sort -u | tail -10
    echo "failed, but not with: $pattern" >&2
    exit 1
  fi
}

first_host=${bootstrap%%,*}

case $check in
  round-trip)
    config "$tls/keystore.p12" > "$dir/client.properties"
    topic=tls-client
    record="tls-client-$RANDOM-$RANDOM"
    "$bin/kafka-topics.sh" --bootstrap-server "$bootstrap" --command-config "$dir/client.properties" \
      --create --if-not-exists --topic "$topic"
    echo "$record" | "$bin/kafka-console-producer.sh" --bootstrap-server "$bootstrap" \
      --producer.config "$dir/client.properties" --topic "$topic"
    # By partition rather than by group: a group needs __consumer_offsets, whose default replication
    # factor of 3 the single-replica role groups cannot meet.
    read_back=$("$bin/kafka-console-consumer.sh" --bootstrap-server "$bootstrap" \
      --consumer.config "$dir/client.properties" --topic "$topic" --partition 0 --offset earliest \
      --max-messages 1000 --timeout-ms 20000 2>&1 || true)
    if ! grep --quiet --line-regexp --fixed-strings -- "$record" <<<"$read_back"; then
      echo "$read_back" | tail -20 >&2
      echo "record $record not read back" >&2
      exit 1
    fi
    ;;
  refused-without-cert)
    config "" > "$dir/client.properties"
    # `bad_certificate` is what TLS 1.2 sends instead.
    refused "Received fatal alert: (certificate_required|bad_certificate)" \
      "$bin/kafka-topics.sh" --bootstrap-server "$bootstrap" --command-config "$dir/client.properties" --list
    ;;
  refused-untrusted-cert)
    # The client only sends a certificate whose issuer is named in the brokers' certificate request,
    # so a self-signed one is never sent and the brokers refuse a missing certificate instead. Every
    # SecretClass CA has the same name, so a CA with that name is also what a certificate from
    # another SecretClass looks like.
    ca_name=$(keytool -list -v -keystore "$tls/truststore.p12" -storepass "" 2>/dev/null | sed -n 's/^Owner: //p' | head -1)
    [[ -n $ca_name ]] || { echo "no CA in $tls/truststore.p12" >&2; exit 1; }
    keystore=$dir/untrusted.p12
    keytool_quiet() { keytool "$@" -keystore "$keystore" -storepass changeit 2>/dev/null; }
    keytool_quiet -genkeypair -alias ca -keyalg RSA -keysize 2048 -dname "$ca_name" -ext bc:c -validity 2 -storetype PKCS12 >/dev/null
    keytool_quiet -genkeypair -alias client -keyalg RSA -keysize 2048 -dname "CN=untrusted" -validity 2 >/dev/null
    keytool_quiet -certreq -alias client | keytool_quiet -gencert -alias ca -validity 2 -rfc > "$dir/chain.crt"
    keytool_quiet -exportcert -alias ca -rfc >> "$dir/chain.crt"
    keytool_quiet -importcert -alias client -file "$dir/chain.crt" -noprompt >/dev/null
    keytool_quiet -delete -alias ca
    config "$keystore" changeit > "$dir/client.properties"
    refused "Received fatal alert: (certificate_unknown|bad_certificate|unknown_ca)" \
      "$bin/kafka-topics.sh" --bootstrap-server "$bootstrap" --command-config "$dir/client.properties" --list
    ;;
  refused-wrong-host)
    config "$tls/keystore.p12" > "$dir/client.properties"
    host=${first_host%:*}
    port=${first_host##*:}
    ip=$(getent ahostsv4 "$host" | awk 'NR == 1 { print $1 }')
    [[ -n $ip ]] || { echo "cannot resolve $host" >&2; exit 1; }
    refused "No subject alternative names matching IP address" \
      "$bin/kafka-topics.sh" --bootstrap-server "$ip:$port" --command-config "$dir/client.properties" --list
    ;;
  refused-untrusted-server)
    ca_name=$(keytool -list -v -keystore "$tls/truststore.p12" -storepass "" 2>/dev/null | sed -n 's/^Owner: //p' | head -1)
    [[ -n $ca_name ]] || { echo "no CA in $tls/truststore.p12" >&2; exit 1; }
    truststore=$dir/untrusted-ca.p12
    keytool -genkeypair -alias ca -keyalg RSA -keysize 2048 -dname "$ca_name" -ext bc:c -validity 2 \
      -storetype PKCS12 -keystore "$dir/ca.p12" -storepass changeit >/dev/null 2>&1
    keytool -exportcert -alias ca -rfc -keystore "$dir/ca.p12" -storepass changeit 2>/dev/null \
      | keytool -importcert -alias ca -noprompt -storetype PKCS12 -keystore "$truststore" -storepass changeit >/dev/null 2>&1
    config "" | sed "s#^ssl.truststore.location=.*#ssl.truststore.location=$truststore#; s#^ssl.truststore.password=.*#ssl.truststore.password=changeit#" > "$dir/client.properties"
    refused "PKIX path (building|validation) failed" \
      "$bin/kafka-topics.sh" --bootstrap-server "$bootstrap" --command-config "$dir/client.properties" --list
    ;;
  *)
    echo "unknown check: $check" >&2
    exit 2
    ;;
esac
