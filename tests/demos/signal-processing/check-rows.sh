#!/bin/sh
# Runs inside postgresql-timescaledb-0. The NiFi flow downloads one CSV and writes it to
# `conditions`, so a count above zero says NiFi reached the database with working credentials.
set -eu
count=$(psql -d tsdb -tAc 'SELECT count(*) FROM conditions')
echo "conditions holds $count rows"
[ "$count" -gt 0 ]
