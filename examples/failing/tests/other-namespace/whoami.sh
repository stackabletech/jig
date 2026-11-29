#!/bin/sh
# Prints the namespace the pod runs in, which the step's pod: names.
cat /var/run/secrets/kubernetes.io/serviceaccount/namespace
