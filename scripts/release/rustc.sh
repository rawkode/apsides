#!/usr/bin/env bash
# Cargo supplies rustc and its arguments. Keep probes such as rustc -vV intact.
set -euo pipefail
if [[ -n ${CARGO_MANIFEST_DIR:-} ]]; then
    if [[ $CARGO_MANIFEST_DIR == "$APS_REMAP_ROOT"/* ]]; then
        set -- "$@" "--remap-path-prefix=$APS_REMAP_ROOT=/apsides"
    fi
    if [[ -n ${CARGO_HOME:-} ]]; then
        set -- "$@" "--remap-path-prefix=$CARGO_HOME/registry/src=/cargo/registry/src"
    fi
fi
exec "$@"
