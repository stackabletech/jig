#!/usr/bin/env bash
# Runs inside the client. Usage: check_listeners.sh <pod> <address> <port> [<pod> <address> <port> ...]
# Each pod has to answer at the address and port its Listener reports, and its listener volume has
# to record that same address and port.
set -euo pipefail

fetch() {
    curl --silent --show-error --fail --max-time 5 "$1" || {
        echo "FAIL: GET $1" >&2
        exit 1
    }
}

while [ $# -gt 0 ]; do
    pod=$1
    address=$2
    port=$3
    shift 3

    url="http://$address:$port"
    served=$(fetch "$url/pod/name")
    if [ "$served" != "$pod" ]; then
        echo "FAIL: $url, the address of $pod's Listener, is served by '$served'" >&2
        exit 1
    fi

    recorded=$(fetch "$url/listener/default-address/address")
    recorded_port=$(fetch "$url/listener/default-address/ports/http")
    if [ "$recorded:$recorded_port" != "$address:$port" ]; then
        echo "FAIL: $pod's listener volume records $recorded:$recorded_port, its Listener reports $address:$port" >&2
        exit 1
    fi
    echo "$pod answers at $address:$port, which its listener volume records"
done
