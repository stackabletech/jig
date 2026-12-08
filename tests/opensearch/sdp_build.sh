#!/usr/bin/env bash
# Prints the SDP build the installed opensearch-operator names its product images after, the
# `<build>` in `opensearch:<version>-stackable<build>`. Takes the operator's image as an argument
# instead of reading it from the cluster, to check the parsing.
#
# The operator's image tag decides:
# - a release or release candidate (`26.11.0`, `26.11.0-rc1`): that tag
# - a build of main or a pull request (`0.0.0-dev`, `0.0.0-pr123`) or a Tilt build (`tilt-<hash>`):
#   `0.0.0-dev`, the tag of the product images those builds use
# - anything else, and an image without a tag (digest only): an error, since guessing would run
#   the case on images the operator does not use
set -euo pipefail

image=${1:-$(kubectl get deployment --all-namespaces -l app.kubernetes.io/name=opensearch-operator \
  -o jsonpath='{.items[0].spec.template.spec.containers[0].image}')}
name=${image%@*}
name=${name##*/}
if [[ $name != *:* ]]; then
  echo "the opensearch-operator image $image has no tag to read the SDP build from" >&2
  exit 1
fi
tag=${name##*:}
if [[ $tag =~ ^[0-9]+\.[0-9]+\.[0-9]+(-rc[0-9]+)?$ ]]; then
  echo "$tag"
elif [[ $tag =~ ^0\.0\.0-(dev|pr[0-9]+)$ || $tag =~ ^tilt-[0-9a-f]+$ ]]; then
  echo 0.0.0-dev
else
  echo "the opensearch-operator image tag $tag names no SDP build this script knows" >&2
  exit 1
fi
