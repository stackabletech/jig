#!/bin/sh
# usage: tls-handshake.sh <host:port> [client keystore.p12, empty password]
# Exits 0 once the server accepted the TLS session. ZooKeeper answers no HTTP, so the request curl
# sends after the handshake fails either way; only the server's alert tells the two apart.
server=$1 keystore=$2
if [ -n "$keystore" ]; then
  out=$(curl -vsk --max-time 10 --cert-type P12 --cert "$keystore:" "https://$server/" 2>&1)
else
  out=$(curl -vsk --max-time 10 "https://$server/" 2>&1)
fi
echo "$out" | grep -E 'SSL connection using|alert|curl: \('
# close notify is how ZooKeeper ends the session it accepted; any other alert is a refusal.
if echo "$out" | grep 'alert' | grep -qv 'close notify'; then exit 1; fi
case $out in *"SSL connection using"*) exit 0 ;; esac
exit 1
