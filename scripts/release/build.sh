#!/usr/bin/env bash
# Each candidate and its independent rebuild use a clean hosted runner.
set -euo pipefail
rustup toolchain install
export RUSTY_V8_ARCHIVE="$RUNNER_TEMP/v8.a.gz"
pin='.archives["x86_64-unknown-linux-gnu"]'
curl -fsSL "$(jq -er "$pin.url" scripts/rusty-v8/pins.json)" -o "$RUSTY_V8_ARCHIVE"
echo "$(jq -er "$pin.sha256" scripts/rusty-v8/pins.json)  $RUSTY_V8_ARCHIVE" | sha256sum -c -
export SOURCE_DATE_EPOCH
SOURCE_DATE_EPOCH=$(git show -s --format=%ct HEAD)
# A subsequent frozen resolution needs every locked crate, including non-host ones.
cargo fetch --locked
# The distribution ships the generated Kubernetes modules, which Git does not track.
deno install --frozen
deno run --allow-all packages/compiler/src/kubernetes.ts
python3 scripts/package_cli.py --profile release --output "$RUNNER_TEMP/prefix" \
    --target-dir "$RUNNER_TEMP/build-target"
python3 scripts/release/relocate.py --prefix "$RUNNER_TEMP/prefix" \
    --target-dir "$RUNNER_TEMP/controller-target"
controller=$(sha256sum "$RUNNER_TEMP/controller-target/release/controller" | cut -d ' ' -f1)
stage=$(python3 scripts/release/gate.py stage --dist dist --prefix "$RUNNER_TEMP/prefix")
echo "controller=$controller" >> "$GITHUB_OUTPUT"
echo "stage=$stage" >> "$GITHUB_OUTPUT"
echo "Standalone test controller SHA-256 $controller" >> "$GITHUB_STEP_SUMMARY"
echo "Staged manifest SHA-256 $stage" >> "$GITHUB_STEP_SUMMARY"
