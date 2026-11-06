#!/usr/bin/env bash
# Runs inside the client. Usage: fetch_address.sh <address> <port>
# Fetches, over HTTPS verified against the `tls` CA, the address nginx's listener volume records,
# and compares it with the address it was reached at.
set -euo pipefail

address=$1
port=$2

served=$(curl --silent --show-error --fail --cacert /stackable/tls/ca.crt "https://$address:$port/listener/default-address/address")
if [ "$served" != "$address" ]; then
    echo "FAIL: reached nginx at $address, and its listener volume records '$served'" >&2
    exit 1
fi
echo "nginx at $address:$port presented a certificate for $address"
