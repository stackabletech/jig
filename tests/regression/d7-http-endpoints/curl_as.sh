#!/usr/bin/env bash
# usage: curl_as.sh <first part of a principal in /stackable/kerberos/keytab> <url>
# Fails unless the answer is 2xx.
set -euo pipefail
principal=$(klist -k /stackable/kerberos/keytab | awk -v p="$1/" 'index($2, p) == 1 { print $2; exit }')
export KRB5CCNAME=FILE:/tmp/krb5cc_$1
kinit -kt /stackable/kerberos/keytab "$principal"
curl --negotiate -u : --insecure --fail --silent --show-error --output /dev/null --write-out '%{http_code}\n' "$2"
