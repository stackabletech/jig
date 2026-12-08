#!/usr/bin/env bash
# Prints the SDP build the installed opensearch-operator names its product images after, the
# `<build>` in `opensearch:<version>-stackable<build>`: its own version for a release, and
# `0.0.0-dev` for a build of main or of a pull request, whose images are tagged that way.
set -euo pipefail

image=$(kubectl get deployment --all-namespaces -l app.kubernetes.io/name=opensearch-operator \
  -o jsonpath='{.items[0].spec.template.spec.containers[0].image}')
tag=${image%@*}
tag=${tag##*:}
if [[ $tag =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
  echo "$tag"
else
  echo 0.0.0-dev
fi
