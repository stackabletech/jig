#!/bin/sh
# The directory before Druid depends on it, from inside the OpenLDAP pod: Druid's bind account finds
# the user it logs in, over both ports.
#
#   check_bind.sh <namespace> <user>
#
# ldaps:// names the pod rather than localhost, because the certificate is issued for the pod's
# names, and verifies it against the CA the pod's certificate came with.
set -eu

NAMESPACE="$1"
USER="$2"
BIND_DN="cn=druid-bind,dc=example,dc=org"
BIND_PASSWORD='bindPasswordWithSpecialCharacter\@<&>"'"'"
BASE="ou=users,dc=example,dc=org"

for URL in ldap://localhost:1389 "ldaps://openldap-0.openldap.$NAMESPACE.svc.cluster.local:1636"; do
  LDAPTLS_CACERT=/tls/ca.crt ldapsearch -H "$URL" -D "$BIND_DN" -w "$BIND_PASSWORD" -b "$BASE" "(uid=$USER)" dn \
    | grep --fixed-strings "dn: uid=$USER,$BASE"
  echo "[OK] $BIND_DN finds $USER over $URL"
done
