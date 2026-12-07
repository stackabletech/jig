#!/bin/sh
# Bind as the seeded user over both ports, from inside the OpenLDAP pod.
#
#   check_bind.sh <namespace> <password>
#
# `LDAPTLS_CACERT=... ldapsearch` sets the CA for that one command. Passed to `bash -c` as a single
# word, bash would run only the assignment and never bind over TLS.
#
# ldaps:// names the pod rather than localhost, because the certificate is issued for the pod's
# names.
set -eu

NAMESPACE="$1"
PASSWORD="$2"
USER_DN="cn=integrationtest,ou=users,dc=example,dc=org"
BASE="ou=users,dc=example,dc=org"

ldapsearch -H ldap://localhost:1389 -D "$USER_DN" -w "$PASSWORD" -b "$BASE" > /dev/null
echo "[OK] $USER_DN binds over ldap://"

LDAPTLS_CACERT=/tls/ca.crt ldapsearch -H "ldaps://openldap-0.openldap.$NAMESPACE.svc.cluster.local:1636" \
  -D "$USER_DN" -w "$PASSWORD" -b "$BASE" > /dev/null
echo "[OK] $USER_DN binds over ldaps://"
