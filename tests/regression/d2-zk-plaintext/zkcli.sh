#!/bin/sh
# usage: zkcli.sh <tls|plain> <host:port> <zkCli command...>
# tls uses the keystore and truststore the ZooKeeper server pod mounts.
mode=$1 server=$2; shift 2
if [ "$mode" = tls ]; then
  export CLIENT_JVMFLAGS="-Dzookeeper.clientCnxnSocket=org.apache.zookeeper.ClientCnxnSocketNetty -Dzookeeper.client.secure=true -Dzookeeper.ssl.keyStore.location=/stackable/server_tls/keystore.p12 -Dzookeeper.ssl.keyStore.password= -Dzookeeper.ssl.trustStore.location=/stackable/server_tls/truststore.p12 -Dzookeeper.ssl.trustStore.password="
fi
exec /stackable/zookeeper/bin/zkCli.sh -server "$server" "$@"
