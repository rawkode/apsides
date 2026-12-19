# GitHub Actions identity and scoped exchange

This profile supports GitHub.com Actions jobs that call a reusable, SHA-pinned deployment workflow from an approved branch. It verifies an RS256 ID token locally before constructing a provider request. A separate provider authenticates the job again, enforces replay protection and issues a short-lived credential for exactly one operation. The provider protocol below is specific to Apsides. A generic OAuth endpoint cannot serve it without an adapter.

The [local exchange lab](../../examples/fleet/exchange/README.md) tests the pinned TLS transport with synthetic credentials and a real loopback Kubernetes API server.

## Protected configuration

Keep [Policy](src/identity.rs) in the platform's protected configuration. Obtain endpoint, CA, cluster binding and target independently of Git, ConfigMaps, JWT claims and the application build. Verify the selected deployment plan matches the policy's environment, target, namespace, domain, source commit and intended operation before exchange.

The following values illustrate the wire shape. Replace the placeholders, example pins and times before use.

```json
{
  "issuer": "https://token.actions.githubusercontent.com",
  "jwks": {"keys": [
    {"kid":"<pinned-id>", "kty":"RSA", "use":"sig", "alg":"RS256", "n":"<public-modulus>", "e":"AQAB"}
  ]},
  "jwksValidUntil": 1799999999,
  "audience": "urn:apsides:prod-01:production:shop:shop-prod:deploy",
  "subject": "repo:example/shop:environment:production",
  "repository": "example/shop",
  "repositoryId": "1201",
  "repositoryOwnerId": "44",
  "environment": "production",
  "gitRef": "refs/heads/main",
  "eventName": "workflow_dispatch",
  "sha": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
  "workflowRef": "example/shop/.github/workflows/release.yml@refs/heads/main",
  "workflowSha": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
  "jobWorkflowRef": "example/platform/.github/workflows/deploy.yml@bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
  "jobWorkflowSha": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
  "actor": "release-operator",
  "actorId": "502",
  "runnerEnvironment": "github-hosted",
  "providerUrl": "https://issuer.example.com/v1/exchange",
  "providerCaSha256": "sha256:1111111111111111111111111111111111111111111111111111111111111111",
  "target": "production",
  "clusterBinding": "prod-01",
  "namespace": "shop-prod",
  "domain": "shop",
  "purpose": "deploy"
}
```

The platform enrolls the validated RSA public entries from the [issuer's discovery document](https://token.actions.githubusercontent.com/.well-known/openid-configuration) and JWKS. Copy only the six public fields shown. Approve a pin lifetime, stage overlapping keys during rotation and retire compromised keys promptly. The verifier accepts 1–16 distinct key IDs, unpadded base64url moduli of 2048–8192 bits and exponent 65537. No URL in a token is fetched. An unknown key or expired pin blocks the request.

Configure the exact [GitHub OIDC subject and claims](https://docs.github.com/en/actions/reference/security/oidc) emitted by the repository, including immutable IDs where configured. The default environment subject by itself does not establish branch protection, workflow review or approval. Enforce those separately on GitHub and in the provider. Check the workflow's protected caller ID and repository IDs independently of names. Only `push`, `schedule` and `workflow_dispatch` are supported. Reject pull-request jobs and artifacts as privileged callers. Use a separately protected deployment job for previews.

Each operation requests a new token with this exact, single-string audience.

```text
urn:apsides:<clusterBinding>:<target>:<domain>:<namespace>:<purpose>
```

Use one of `capture`, `verify`, `deploy`, `retire` or `publish`. Assign and independently enforce distinct least-privilege bindings per purpose. The verifier requires positive decimal string IDs, a branch ref, the exact caller and reusable workflow paths and SHAs, a fresh `jti` for the provider to consume, and valid `iat`, `nbf` and `exp` against trusted Unix seconds. Maximum token age is 300 seconds. Maximum signed lifetime is 600 seconds. The client does not tolerate a future issue time or an expired token.

## Provider and client responsibilities

1. Decode the protected policy via `fleet::decode::<Policy>` with a 128 KiB limit. Call `policy.begin(&subject_token, now)?` with a freshly sampled clock. The compact JWT is limited to 32 KiB. The method verifies the original signing bytes, rejects duplicate keys and checks each independent binding before generating a 256-bit random nonce.
2. The transport must authenticate the exact HTTPS endpoint using the protected CA pin. Disable redirects. Never log the token, headers, body, provider responses or errors containing those values. POST `exchange.body()` as JSON only on this channel.
3. The request includes `schemaVersion` 1, `subjectToken`, `actor`, `scope`, `audience`, `nonce`, `bindingDigest`, `issuedAt` and `expiresAt`. Independently verify the JWT, trusted target mapping, scope, actor and authorization. Scope contains target, clusterBinding, namespace, domain, environment and purpose. Recompute `bindingDigest` with `compiler_core::digest` over the canonical JSON array below.
4. The provider must atomically consume the issuer and JWT ID in its own durable replay store before granting access, including across retries and replicas. The client nonce rejects a reply intended for another exchange. It cannot enforce provider-wide single use of the ID token. Use a fresh job token if an exchange is interrupted. Never extend a grant on an ambiguous response.
5. The provider returns at most 16 KiB of JSON containing exactly `schemaVersion` 1, the unchanged `scope`, `nonce`, `bindingDigest`, `tokenType` set to `Bearer`, a new opaque `accessToken`, `issuedAt` and `expiresAt`. Issue only within the request window. The grant ends at or before the earliest of the ID token expiry, the JWKS deadline and 300 seconds from request creation.
6. Call `exchange.finish(&bytes, fresh_now)?` only on a successful response from the authenticated endpoint. Use `grant.bearer()` in memory for the matching operation. Recheck the credential deadline and the cluster identity independently before every write. Audit `grant.actor`, `grant.scope` and `grant.expires_at`. A successful exchange does not prove target reachability, Kubernetes permissions or activation.

```text
["apsides.dev/provider-exchange/v1", actor, scope, audience, nonce, issuedAt, expiresAt]
```

## Effective permission checks

`aps fleet capture` and the protected deployment path use Kubernetes `SelfSubjectAccessReview` after authenticating and pinning the responding cluster. The bearer needs permission to create these non-persistent reviews, normally provided by `system:basic-user`. A positive grant on a forbidden probe, an unavailable API, malformed answer, evaluation error or timeout holds the operation. Capture rereads the profile before signing. Deployment checks the provider-issued bootstrap credential and the separate, Secret-bound deployment ServiceAccount through its own guarded client. Both identities are probed again at the registry precondition under the activation deadline.

The [probe list](../platform/src/fleet_access.rs) covers selected privilege escalation, impersonation, token, pod and secret permissions in `kube-system`. The capture identity also faces node and profile namespace checks. A deployment identity has distinct namespaced responsibilities. Run the [API lab](../../examples/fleet/lab/exercise.py) and [bootstrap drill](../../examples/fleet/drill/activation.py) to inject and revoke individual grants on disposable servers.

The probes sample named resources, verbs and namespaces at one instant. They cannot enumerate every possible grant, catch arbitrary name-specific rules or prevent a later binding change. Review effective groups, inherited roles, aggregation and all tenant bindings at onboarding and on change. Independently enforce platform admission and short-lived narrowly scoped credentials. Probes never attempt the prohibited actions.

## Evidence boundary

Run `cargo test --offline -p fleet --test identity` with OpenSSL 3 on PATH. The tests generate ephemeral RSA keys in memory, sign and verify real RS256 tokens and exercise a synthetic in-process provider. They cover wrong claims under the same subject, invalid keys or algorithms, token substitution, expiry, nonce replay, altered scope, duplicate fields and redacted diagnostics. No production issuer, TLS, permission or cluster claim follows from these tests. Live qualification must also test rotation, replay after provider restart, bad CA and hostname, redirects, cross-environment denial, actual short-lived RBAC and expiry before use.
