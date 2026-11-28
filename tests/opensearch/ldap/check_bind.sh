#!/bin/sh
# Bind as a seeded user over LDAPS, from inside the OpenLDAP pod, with the address and CA OpenSearch
# uses, and find the user in `testgroup` or not.
#
#   check_bind.sh <namespace> <user> <member|not-member>
set -eu

NAMESPACE="$1"
USER="$2"
MEMBERSHIP="$3"
USER_DN="cn=$USER,ou=users,dc=stackable,dc=tech"

groups=$(LDAPTLS_CACERT=/tls/ca.crt ldapsearch -LLL -H "ldaps://openldap.$NAMESPACE.svc.cluster.local:1636" \
  -D "$USER_DN" -w "$USER" -b ou=groups,dc=stackable,dc=tech "(member=$USER_DN)" cn)
echo "[OK] $USER_DN binds over ldaps://"

case "$MEMBERSHIP" in
  member) echo "$groups" | grep --quiet --line-regexp "cn: testgroup" ;;
  not-member) ! echo "$groups" | grep --quiet "^cn:" ;;
esac
echo "[OK] $USER_DN is $MEMBERSHIP of testgroup"
