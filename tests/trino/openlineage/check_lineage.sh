#!/bin/sh
# Runs inside the receiver. Passes once one stored event body is a COMPLETE run event naming the
# CTAS output table, so a START event alone, or events for another query, do not count.
set -eu
grep -l -E '"eventType" *: *"COMPLETE"' /tmp/lineage/* 2>/dev/null | xargs -r grep -l nation_copy | grep -q .
