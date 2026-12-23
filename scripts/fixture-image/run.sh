#!/usr/bin/env bash
set -euo pipefail
trap 'exit 0' TERM INT

mode="${APSIDES_FIXTURE_MODE:-${1:-running}}"
case "$mode" in
  success) exit 0 ;;
  failure) exit 23 ;;
  readiness)
    sleep "${APSIDES_READY_AFTER_SECONDS:-1}"
    : > /tmp/apsides-ready
    ;;
  running)
    # Only a single-container Pod may use the HTTP readiness contract.
    # Other containers sharing the same network namespace can still sleep.
    FIXTURE_PORT=8080 /bin/busybox nc -lk -p 8080 -e /fixture/respond.sh &
    site=$!
    FIXTURE_PORT=3000 /bin/busybox nc -lk -p 3000 -e /fixture/respond.sh &
    api=$!
    trap 'kill "$site" "$api" 2>/dev/null || true; exit 0' TERM INT
    wait "$site" "$api" || true
    trap 'exit 0' TERM INT
    ;;
  *) exit 64 ;;
esac

while true; do
  sleep 1 &
  wait "$!" || true
done
