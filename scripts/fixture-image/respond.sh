#!/usr/local/bin/bash
# The workload fixture only acknowledges a kubelet HTTP GET on /. Never
# reflect request bytes, inspect files, or expose the container environment.
set -eu
IFS= read -r -t 2 -n 2048 request || exit 1
for ((i=0; i<32 && SECONDS<3; i++)); do
  IFS= read -r -t 2 -n 2048 header || exit 1
  [[ "$header" == $'\r' ]] || continue
  case "$request" in
    'GET / HTTP/1.'[01]$'\r')
      printf 'HTTP/1.0 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\nok\n' ;;
    *) printf 'HTTP/1.0 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n' ;;
  esac
  exit 0
done
exit 1
