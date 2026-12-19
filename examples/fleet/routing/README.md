# Ingress class and stable DNS drill

This [roadmap](../../../docs/ROADMAP.md) A6/D3 check runs on a trusted, isolated Linux x86-64 worker.
Use Python 3.12 with PyYAML, OpenSSL 3, and the [pinned API tools](../../../compatibility/operators/README.md)
on PATH. Allow IPv4 loopback TCP and UDP listeners. Docker and an existing cluster are unnecessary.

Set `APSIDES_COMPAT_CACHE` to use a different verified cache directory. The only cached input is `envoy.yaml`, by default at `work/compatibility/cache/envoy.yaml`, from the
[compatibility pins](../../../compatibility/pins.py). On a separate networked preparation worker,
`python3 -B compatibility/fetch.py --cache work/compatibility/cache --live` populates that cache.
The drill checks the manifest digest and extracts just the HTTPRoute CRD.
It also verifies the kube-apiserver 1.34.3 and etcd 3.6.5 executable digests before launch.

Run from the repository root with no production credentials.

```sh
python3 -B examples/fleet/routing/run.py
python3 -B -m unittest discover -s examples/fleet/routing -v
```

Both commands use throwaway keys, tokens, temporary storage and ephemeral loopback ports.
The [API fixture](../lab/control_plane.py) runs with a private CA, fresh home directory
and empty kubeconfig. Neither command changes host DNS or queries a public resolver.
For packet and policy checks without listeners, run
`python3 -B examples/fleet/routing/test_routing.py Controls -v`.

## Observations

* **D3** uses the Kubernetes defaulting plugin on CREATE dry runs. With zero, one and
  two default classes the implicit result is absent, `default-a`, then the newer
  `default-z`. A separate explicit CREATE dry run and a persisted Ingress retain
  `lab-approved` throughout. The caller checks the original plan before defaulting.
  The local controller checks the class UID, controller name, host, TLS binding and
  Service. A validating admission policy denies the writer's attempted switch to
  `default-z` with HTTP 403. The original Ingress still serves blue.
* **A6** stores an independently provisioned zone in an immutable ConfigMap.
  The route writer and status reporter cannot delete it. The writer also cannot read
  the TLS Secret or acknowledge its own changes. Only the fixture administrator
  provisions these objects. Each observation checks the zone UID and resource version.
  The one-record UDP server serves a private copy, independent of route status.
* A test controller writes HTTPRoute status through the real status subresource.
  The local edge only switches after matching the exact route, parent, controller,
  Service and current-generation `Accepted=True` and `ResolvedRefs=True`.
  Every pending generation keeps the previous selection. Generation 2 rejects
  green and keeps blue. Generation 3 restores the blue plan. Generation 4 accepts
  green. Generation 5 initially rejects rollback and keeps green until a new
  acknowledgement activates blue. An edge without a verified selection returns 503.
* Each sample sends a fresh DNS query for `shop.staging.apsides.test`. The answer
  must be authoritative and contain exactly one A record for `127.0.0.1` with a
  60-second TTL. The client connects to that address on the fixture TLS port,
  checks the private CA, exact SAN, leaf fingerprint and remaining certificate
  lifetime, then checks the HTTP response and which backend received the request.
  A mismatched hostname fails TLS verification. A wrong HTTP Host returns 421.

The runner writes one JSON object with `schemaVersion=apsides.dev/routing-lab/v1`
and `result=passed` on success. `D3` records class observations. Each `A6` row pairs
the desired backend and route decision with the observed backend and revision.
The class rejection row describes the still-accepted original route. `requests`
counts the 13 successful application requests. `dns`, `tls`, `denials` and the
HTTPRoute UID summarize the checks. Temporary UIDs and leaf hashes vary per run.
On failure the runner exits nonzero and prints only the exception type and a failed result.

## Limits

The API, admission, RBAC, stored objects and DNS, TLS and HTTP traffic are real.
The Ingress and Gateway controllers and Service forwarding are Python fixtures.
The Gateway parent is a test identity. The two backends are local HTTP servers.
This drill exercises the retention policy under injected rejection. It runs no
ExternalDNS, public DNS provider, recursive cache, cert-manager, scheduler, Pod
network or vendor gateway. It checks the TTL on the wire and availability at
each sample. Cache propagation and continuous availability between samples
require independent evidence in a deployed environment.
