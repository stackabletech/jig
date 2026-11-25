#!/usr/bin/env bash
# Usage: expect-rejected.sh <message> <command...>
# Passes when the command fails and its output contains the message. The API server's admission
# rejects these requests, so there is nothing to poll.
set -uo pipefail

want=$1
shift

if out=$("$@" 2>&1); then
  echo "$out"
  echo "accepted, expected a rejection with: $want" >&2
  exit 1
fi
if ! grep --quiet --fixed-strings -- "$want" <<<"$out"; then
  echo "$out"
  echo "rejected, but not with: $want" >&2
  exit 1
fi
