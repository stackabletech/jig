#!/usr/bin/env bash
# Usage: hdfs_as_testuser.sh prepare
#        hdfs_as_testuser.sh owned-by <user> <hdfs path>...
#
# Runs as `testuser`, HDFS's superuser here. `prepare` makes the directories the metastore writes to
# and gives them to `access-hive`. `owned-by` requires each path to be a directory owned by <user>.
set -euo pipefail

principal=$(klist -k /stackable/kerberos/keytab | awk 'index($2, "testuser/") == 1 { print $2; exit }')
# The discovery ConfigMap names the namenodes' principal as `nn/...@${env.KERBEROS_REALM}`.
realm=$(grep -oP 'default_realm = \K.*' /stackable/kerberos/krb5.conf)
export KERBEROS_REALM=$realm
kinit -kt /stackable/kerberos/keytab "$principal"

case $1 in
  prepare)
    hdfs dfs -mkdir -p /stackable /access-hive
    hdfs dfs -chown -R access-hive /stackable /access-hive
    hdfs dfs -ls -d / /stackable /access-hive
    ;;
  owned-by)
    user=$2
    shift 2
    for path in "$@"; do
      stat=$(hdfs dfs -stat '%u %F' "$path")
      echo "$path: $stat"
      if [[ "$stat" != "$user directory" ]]; then
        echo "$path is not a directory owned by $user" >&2
        exit 1
      fi
    done
    ;;
  *)
    echo "unknown command '$1'" >&2
    exit 2
    ;;
esac
