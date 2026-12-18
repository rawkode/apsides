# Isolated shop previews

This platform adapter exercises the two preview entries in the [seven-target fleet](../README.md).
It owns namespace enrollment, quota, network policy and routing requests. The protected
profile publisher owns projection contents. The application controller owns the Service
and Deployment. No PR code runs in the provisioner.

## Run the local drill

Use Linux, Python 3.10+, OpenSSL 3, the repository's Rust and Deno build dependencies,
`kube-apiserver` and `kubectl` v1.34.3 and etcd v3.6.5 on PATH. From the repository root run

```sh
cargo build --locked -p cli
python3 -m unittest discover -s examples/fleet/previews -v
```

Set `APS` to test a different built CLI. The [control plane](../lab/control_plane.py)
uses loopback sockets, a private temporary CA, disposable identities and an empty etcd
directory. The tests never select the current kubeconfig. Do not install
[fixture.py](fixture.py) on a shared cluster. It creates test identities, RBAC and
admission controls and uses minimal storage schemas for Certificate and DNSEndpoint.

| Exercise | Required result |
|---|---|
| Two live enrollments | Rust resolves and compiles PRs 142 and 143 using actual namespace and projection UIDs. Each compiled host matches its own Ingress. Restricted Pod admission accepts the compiled template in server dry-run and rejects a variant allowing privilege escalation. |
| Privilege separation | A PR author cannot create namespaces. A router cannot claim a peer's hostname via Ingress, Certificate or DNSEndpoint. Cleanup cannot delete a peer's route or namespace. Admission denies additional NetworkPolicies from the provisioner. An independently injected policy blocks enrollment. |
| 12 simultaneous PRs, four slots | Exactly four distinct hosts and namespace UIDs. The API denies a PVC dry run after a simulated quota status update. Duplicate retries preserve identity. A terminating namespace still consumes capacity. |
| [A8](../../../docs/ROADMAP.md) | List 101 PRs across two pages during a close. Keep the omitted open PR and unrelated PVC. Hold on a missing direct read or cycling cursor. |
| Recovery | Persist the platform time watermark even on denied attempts. Reject stale approvals after clock rollback, restart or reopen, recheck after each delete, retain writer uncertainty, refuse a lost create response, same-name replacements, foreign PVCs and stale namespace UID or resourceVersion. |

## Operate the adapter

1. Keep one absolute, private local directory per protected installation. Set mode
   `0700` and call `Previews(directory, platform, source, initialize=True)` once.
   Reopen without the flag. SQLite reserves hosts and capacity together. Linux file
   locks serialize each PR. Keep the database, lock files and clock outside the
   application checkout. A missing inventory blocks restart. Preserve tombstones and
   recover the original state under a writer freeze. An external checkpoint is needed
   to detect rollback of the entire directory.
2. Run `scan(grants)` periodically even if webhooks stop. The trusted source supplies
   `page(cursor)` returning up to 100 PR numbers and an opaque next cursor or
   `None`, plus direct `get(number)` observations. Complete the listing within 100
   pages. Recheck known active slots even when missing from every page. The issuer
   must authenticate both repositories, advance the version on each change and
   assign a new lifecycle on every reopen, including a missed close with the same
   head. A bad listing stops the scan. A fork, ambiguous identity or failed
   direct read holds only that PR. Inspect each returned `hold` and alert the
   platform owner even when unrelated targets succeeded.
3. An independent reviewer supplies a `Grant` for one exact observation and a
   digest-pinned shop image. Maximum lifetime is one hour with a fixed expiry per
   lifecycle. The adapter derives the namespace and hostname from the same identity
   tuple as Rust. Each namespace requests restricted pod security, a four-pod
   budget, zero persistent claims, no egress and inbound TCP 8080 only from the
   preview gateway namespace. Inspect the returned `target` before adding it to
   protected inventory. Resolve, compile and approve the deployment independently.
   An absent target grants no deployment or prune authority.
4. Close, supersession or expiry produces a `review` proposal with the old
   enrollment, current direct observation, cluster UID, exact object UIDs and delete
   paths. Removing a catalog entry alone has no effect. Verify the entire namespace
   is disposable, fence all writers, drain every outstanding request and approve
   that exact `planDigest`. Pass a verified `Retirement` valid for at most five
   minutes to `reconcile(number, approvals=[decision])`. Keep the fence in force
   throughout cleanup. Never accept a decision from a PR.
5. The adapter deletes the DNS request, Ingress, Certificate and finally the namespace.
   Each delete needs a fresh direct PR read, cluster check and Kubernetes UID and
   resourceVersion preconditions. A `Hold` or failed request requires investigation.
   Check the current owner and UID before retry. Never adopt by name or overwrite
   the inventory with replacement UIDs. For `terminating`, let the owning controller
   finish. Only confirmed absence releases the slot. Never clear finalizers by force.

## Boundaries for deployment

The PR service, reviewer decisions, drain attestations and profile data are fixtures.
The adapter accepts verified decisions in memory. The booleans alone cannot establish
authority. For integration, bind the plan digest to `closeDigest` in the
[profile journal](../../../crates/fleet/src/fence.rs) and check its witnessed
retirement, member lifecycle and independent signed drain certificate. Require a
separate [OIDC exchange](../../../crates/fleet/IDENTITY.md) with audience
`urn:apsides:preview-01:<target>:<domain>:<namespace>:retire` from a protected job.
Bind the response to that lifecycle and replace the lab's static identities with
short-lived, purpose-specific credentials. Keep the observer and provisioner separate.

The lab has no namespace controller, workload scheduler, CNI, ingress controller,
certificate issuer or DNS provider. Namespace deletion reaches **Terminating**.
The protected [projection policy](../platform/profiles.yaml) also needs a separate
authorized retirement procedure before production namespace finalization. The drill
checks API objects and authorization. It does not demonstrate application rollout,
quota accounting by controllers, packet isolation, TLS issuance, public DNS withdrawal,
cleanup latency or serving cutoffs. Expiry blocks enrollment and opens review.
Enforce a hard serving deadline independently at the gateway.
