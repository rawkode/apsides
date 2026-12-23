#!/bin/sh
set -eu

# The disposable cluster checks verify this same Linux x86-64 binary.
bin=${1:?choose the test tools directory}
kind=$(mktemp "$bin/.kind.XXXXXX")
trap 'rm -f -- "$kind"' EXIT
curl --fail --silent --show-error --location \
  https://github.com/kubernetes-sigs/kind/releases/download/v0.31.0/kind-linux-amd64 \
  --output "$kind"
echo "eb244cbafcc157dff60cf68693c14c9a75c4e6e6fedaf9cd71c58117cb93e3fa  $kind" | sha256sum --check
chmod 700 "$kind"
mv -T "$kind" "$bin/kind"
