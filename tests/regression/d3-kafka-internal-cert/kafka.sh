#!/bin/sh
# usage: kafka.sh <dir with keystore.p12 and truststore.p12> <trust> <kafka tool> <args...>
# trust is `store` for the directory's truststore, or the host:port whose certificate chain to trust as presented,
# so a refusal can only come from the server. Hostname verification is off for the same reason.
dir=$1 trust=$2 tool=$3; shift 3
truststore="ssl.truststore.location=$dir/truststore.p12
ssl.truststore.password="
if [ "$trust" != store ]; then
  openssl s_client -connect "$trust" -showcerts </dev/null 2>/dev/null | awk '/BEGIN CERT/,/END CERT/' > /tmp/chain.pem
  truststore="ssl.truststore.type=PEM
ssl.truststore.location=/tmp/chain.pem"
fi
cat > /tmp/client.properties <<P
security.protocol=SSL
ssl.keystore.location=$dir/keystore.p12
ssl.keystore.password=
$truststore
ssl.endpoint.identification.algorithm=
default.api.timeout.ms=20000
request.timeout.ms=10000
P
exec "/stackable/kafka/bin/$tool" --command-config /tmp/client.properties "$@"
