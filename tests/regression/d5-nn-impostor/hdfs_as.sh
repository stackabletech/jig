#!/usr/bin/env bash
# usage: hdfs_as.sh <first part of a principal in /stackable/kerberos/keytab> <hdfs dfs args...>
set -euo pipefail
user=$1; shift
principal=$(klist -k /stackable/kerberos/keytab | awk -v p="$user/" 'index($2, p) == 1 { print $2; exit }')
# The discovery ConfigMap names the namenodes' principal with ${env.KERBEROS_REALM}.
realm=$(grep -oP 'default_realm = \K.*' /stackable/kerberos/krb5.conf)
export KERBEROS_REALM=$realm
export KRB5CCNAME=FILE:/tmp/krb5cc_$user
kinit -kt /stackable/kerberos/keytab "$principal"
hdfs dfs "$@"
