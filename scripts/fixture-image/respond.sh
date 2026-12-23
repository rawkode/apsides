#!/usr/local/bin/bash
# Acknowledge only the two fixed, port-specific kubelet probes. Never
# reflect request bytes, inspect files, or expose the container environment.
set -eu
IFS= read -r -t 2 -n 2048 request || exit 1
for ((i=0; i<32 && SECONDS<3; i++)); do
  IFS= read -r -t 2 -n 2048 header || exit 1
  [[ "$header" == $'\r' ]] || continue
  case "$FIXTURE_PORT $request" in
    '8080 GET / HTTP/1.'[01]$'\r')
      printf 'HTTP/1.0 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\nok\n' ;;
    '3000 GET /messages?select=id&limit=0 HTTP/1.'[01]$'\r')
      printf 'HTTP/1.0 200 OK\r\nContent-Type: application/json\r\nContent-Length: 3\r\nConnection: close\r\n\r\n[]\n' ;;
    *) printf 'HTTP/1.0 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n' ;;
  esac
  exit 0
done
exit 1
