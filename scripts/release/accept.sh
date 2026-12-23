#!/usr/bin/env bash
# Acceptance runs the extracted binary. Never rebuild aps in this job.
set -euo pipefail
prefix="$RUNNER_TEMP/relocated/aps"
python3 scripts/release/gate.py verify --dist dist --prefix "$prefix"

rustup toolchain install
# Includes non-host targets required by offline cargo vendor.
cargo fetch --locked
cargo install --locked --version 0.5.9 cargo-cyclonedx
export PATH="$RUNNER_TEMP:$PATH"
curl -fsSL https://github.com/kubernetes-sigs/kind/releases/download/v0.31.0/kind-linux-amd64 -o "$RUNNER_TEMP/kind"
echo "eb244cbafcc157dff60cf68693c14c9a75c4e6e6fedaf9cd71c58117cb93e3fa  $RUNNER_TEMP/kind" | sha256sum -c -
chmod +x "$RUNNER_TEMP/kind"
bun install --frozen-lockfile --ignore-scripts
bun run generate
bun scripts/example-types.ts

export APSIDES_CONTAINER_ENGINE=docker
export APSIDES_RUSTY_V8_CACHE="$RUNNER_TEMP/verified-v8"
export APSIDES_BUILD_CACHE="$RUNNER_TEMP/controller-builds"
export APSIDES_ACCEPTANCE_INPUTS="$PWD/work/acceptance/inputs.json"
for image in \
    rust@sha256:82150a52ec202c1b14d7817e14516c392bb7f5cfebd88f1ed531cb37ebd39922 \
    "$(cat scripts/runtime-base/reference)" \
    kindest/node:v1.34.3@sha256:08497ee19eace7b4b5348db5c6a1591d7752b164530a36f855cb0f2bdcbadd48
do
    docker pull --quiet "$image"
done
cargo run --locked -p acceptance --bin acceptance-prepare -- \
    --aps "$prefix/bin/aps" --output work/acceptance
# These are native CLI claims. Optional partner profiles have independent gates.
cargo test --locked -p acceptance --test kind -- --ignored --test-threads=1 --skip partners::
receipt=$(python3 scripts/release/gate.py accept --dist dist --prefix "$prefix")
echo "receipt=$receipt" >> "$GITHUB_OUTPUT"
echo "Accepted manifest $EXPECTED_STAGE with receipt $receipt" >> "$GITHUB_STEP_SUMMARY"
