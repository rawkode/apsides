# Test a pinned provider with a disposable Kubernetes API

This exercise connects the [verified GitHub-shaped identity](../../../crates/fleet/IDENTITY.md)
to the CLI's [HTTPS exchange](../../../crates/cli/src/commands/fleet/exchange.rs) and
[pinned cluster client](../../../crates/cli/src/commands/fleet/discovery.rs). It runs entirely
on IPv4 loopback. Use a trusted isolated worker because the disposable etcd service listens
on loopback HTTP. No kubeconfig, cloud account, GitHub job or existing cluster is required.

From the repository root, use the pinned Rust toolchain, cached Cargo dependencies, Python 3,
OpenSSL 3, etcd 3.6.5 and kube-apiserver 1.34.3 on PATH. Permit local sockets on 127.0.0.1.

```sh
cargo test --locked --offline -p cli --bin aps commands::fleet::exchange::tests
python3 -B examples/fleet/exchange/test_live.py
```

The first command runs the standalone transport tests. It intentionally skips the test that
requires a disposable API server. The second command builds that test offline, starts an
[isolated control plane](../lab/control_plane.py), runs the test and closes both services.

## The path under test

1. The harness creates a fresh namespace and service account. RBAC grants only two object
   reads for the test, the `kube-system` namespace and `shop-staging/apsides-environment`.
   The bootstrap credential stays in the control plane harness. A Kubernetes TokenRequest
   issues the constrained test token. A private pipe supplies it to the test provider.
2. A synthetic issuer signs one fresh RS256 identity with an ephemeral key. The client reads
   the compact JWT from a private temporary file and verifies all policy bindings. Only the
   test build resolves the two reserved `.invalid` fixture names to loopback.
3. The provider presents a certificate for the requested hostname. Its trust root is distinct
   from the API server CA. It checks the job signature, actor, operation, target, nonce binding
   and request time. This fixture permits one request for its single issued identity. Its
   one-use counter lasts for the provider process.
4. The CLI accepts a bounded, nonce-bound response over the pinned TLS connection. The returned
   bearer stays in memory. The normal Kubernetes client verifies the cluster's pinned CA,
   reads the system namespace UID, then checks the source UID and profile. An unrelated
   ConfigMap read and a dry-run update of the approved profile must both receive HTTP 403.

The local provider issues a 60-second grant. The disposable Kubernetes token has a separate
600-second server lifetime. The harness discards the control plane after the test. A real
provider must enforce operation scope and expiry at the target and maintain a durable
cross-replica replay store. This exercise does not qualify a production issuer or a deployment.

## Transport contract

- Pin `providerCaSha256` to `sha256:` plus the lowercase SHA-256 of the **exact PEM file
  bytes**, including line endings. Supply a single CA certificate, at most 64 KiB. Do not
  add ambient roots. The URL is a protected canonical HTTPS endpoint with a DNS hostname.
- Read at most 32 KiB of compact JWT plus an optional line ending. Send one HTTP/1.1 JSON
  POST after TLS authentication. A single ten-second deadline covers DNS, one TCP connection,
  TLS, headers and body. The client uses no proxy, redirect, retry or background connection.
- Expect 200 and one JSON content type. Reject content encodings, trailers and bodies over
  16 KiB, including chunked responses. Resample the clock and verify the response with
  `Exchange::finish`. Errors never include provider bodies, token values or parser diagnostics.
- On rejection or ambiguity, stop. Check the provider receipt using the protected audit path
  and request a fresh job identity before another authorized exchange.
