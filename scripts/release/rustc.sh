#!/usr/bin/env bash
# package_cli.py stages the sources beneath a randomly named prefix. Do
# not embed its spelling in panic locations or other source paths.
set -euo pipefail
if [[ ${CARGO_MANIFEST_DIR:-} == */share/apsides/crates/* ]]; then
    exec "$@" --remap-path-prefix="${CARGO_MANIFEST_DIR%/crates/*}=/apsides"
fi
exec "$@"
