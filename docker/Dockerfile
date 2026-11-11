# syntax=docker/dockerfile:1.16.0@sha256:e2dd261f92e4b763d789984f6eab84be66ab4f5f08052316d8eb8f173593acf7
# check=error=true

# Built natively per architecture, so TARGETARCH is the build machine's own.
#
#   docker build --file docker/Dockerfile --build-arg VERSION=0.1.0 --tag jig:0.1.0 .

ARG RUST_IMAGE=docker.io/library/rust:1.97.1-alpine@sha256:3c38f3f82c2f3d73da3b38e18d279393a04cb43ddded0e35088a8c3324d40900

FROM ${RUST_IMAGE} AS builder

SHELL ["/bin/ash", "-euo", "pipefail", "-c"]

# ring compiles C, and the musl target links it statically.
# hadolint ignore=DL3018
RUN apk add --no-cache gcc musl-dev

WORKDIR /src
COPY . /src

RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked --package jig-cli \
    && cp target/release/jig /jig

FROM ${RUST_IMAGE} AS tools

SHELL ["/bin/ash", "-euo", "pipefail", "-c"]

ARG TARGETARCH
# kubectl is supported against an API server one minor version either side of its own.
ARG KUBECTL_VERSION=1.36.5
ARG KUBECTL_SHA256_AMD64=33bc88a24c3b09cf55bfd59e6ca977881b61fc3f25ab65bc80c65b430248648e
ARG KUBECTL_SHA256_ARM64=88fc1aca8fd0c1b44fe379f67c39bd6858bdfc50241dc55775f84d0f5b31da3a
ARG HELM_VERSION=4.3.1
ARG HELM_SHA256_AMD64=0403a88ae20913d11b10a2467b50087721fea7581736da6b9d3992f5357fe54b
ARG HELM_SHA256_ARM64=8cf8f66ecbc252ac8f7f06cca68aba88508ddfde3a6a34feb1678ad1694b4f88
# stackablectl is licensed under OSL-3.0, unlike the Apache-2.0 rest of the image.
# A demo case needs 1.5.0 or later for `demo uninstall`, and the binary is linked against glibc 2.39.
ARG STACKABLECTL_VERSION=1.5.2
ARG STACKABLECTL_SHA256_AMD64=01dbbba8b28091e299ae2753a3cbb36edaa2391933e192cc867f4d0d2ae48a72
ARG STACKABLECTL_SHA256_ARM64=3ea44d6018ad40183ac238123eeba1798c45f44848bc03809432389ffb40c27c

WORKDIR /tools
RUN case "$TARGETARCH" in \
      amd64) kubectl_sha="$KUBECTL_SHA256_AMD64"; helm_sha="$HELM_SHA256_AMD64"; stackablectl_sha="$STACKABLECTL_SHA256_AMD64"; rust_arch=x86_64 ;; \
      arm64) kubectl_sha="$KUBECTL_SHA256_ARM64"; helm_sha="$HELM_SHA256_ARM64"; stackablectl_sha="$STACKABLECTL_SHA256_ARM64"; rust_arch=aarch64 ;; \
      *) echo "unsupported architecture: $TARGETARCH" >&2; exit 1 ;; \
    esac \
    && wget -q -O kubectl "https://dl.k8s.io/release/v${KUBECTL_VERSION}/bin/linux/${TARGETARCH}/kubectl" \
    && echo "$kubectl_sha  kubectl" | sha256sum -c - \
    && wget -q -O helm.tar.gz "https://get.helm.sh/helm-v${HELM_VERSION}-linux-${TARGETARCH}.tar.gz" \
    && echo "$helm_sha  helm.tar.gz" | sha256sum -c - \
    && tar -xzf helm.tar.gz --strip-components=1 "linux-${TARGETARCH}/helm" \
    && rm helm.tar.gz \
    && wget -q -O stackablectl "https://github.com/stackabletech/stackable-cockpit/releases/download/stackablectl-${STACKABLECTL_VERSION}/stackablectl-${rust_arch}-unknown-linux-gnu" \
    && echo "$stackablectl_sha  stackablectl" | sha256sum -c - \
    && chmod 0755 kubectl helm stackablectl

FROM registry.access.redhat.com/ubi10/ubi-minimal:latest@sha256:c769ab6615ab32d02d5b3d65ff2eae6bc668ba823e77f46b78a4181f54d17a27

ARG VERSION
ARG RELEASE="1"

LABEL name="jig"
LABEL maintainer="info@stackable.tech"
LABEL vendor="Stackable GmbH"
LABEL version="${VERSION}"
LABEL release="${RELEASE}"
LABEL summary="Kubernetes integration test runner"
LABEL description="Runs Kubernetes integration tests for the Stackable Data Platform operators, with kubectl, helm and stackablectl for the steps that call them."

LABEL org.opencontainers.image.authors="info@stackable.tech"
LABEL org.opencontainers.image.url="https://github.com/stackabletech/jig"
LABEL org.opencontainers.image.source="https://github.com/stackabletech/jig"
LABEL org.opencontainers.image.vendor="Stackable GmbH"
LABEL org.opencontainers.image.licenses="Apache-2.0"
LABEL org.opencontainers.image.version="${VERSION}"
LABEL org.opencontainers.image.title="jig"
LABEL org.opencontainers.image.description="Kubernetes integration test runner"

SHELL ["/bin/bash", "-euo", "pipefail", "-c"]

# `run:` and `assert:` run under bash, and suites call jq, timeout and grep in them.
# tar is for `kubectl cp`, which a `program:` step uses.
# util-linux-core has the `kill` binary jig signals a process group with on an interrupt.
# hadolint ignore=DL3041
RUN microdnf install -y --nodocs --setopt=install_weak_deps=0 \
      jq \
      tar \
      util-linux-core \
    && microdnf clean all \
    && rm -rf /var/cache/yum

COPY --from=tools /tools/kubectl /tools/helm /tools/stackablectl /usr/local/bin/
COPY --from=builder /jig /usr/local/bin/jig
COPY LICENSE /licenses/LICENSE

# CI mounts its workspace and runs the image with its own UID, which has no entry in /etc/passwd.
# A HOME every UID can write to gives helm, kubectl and stackablectl somewhere for their caches.
ENV HOME=/home/jig
RUN mkdir -p "$HOME" && chmod 1777 "$HOME"

USER 1000:0
WORKDIR /work
ENTRYPOINT ["jig"]
CMD ["--help"]
