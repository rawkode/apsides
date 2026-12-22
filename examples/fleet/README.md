# One application across seven targets

Run from the checkout with OpenSSL 3, Python 3.10 or newer and the Rust toolchain.

```sh
cargo build --locked -p cli
python3 examples/fleet/demo.py --output work/first-matrix
```

Choose a fresh output directory each time. The demo generates ephemeral Ed25519 keys and mock platform data, resolves the fleet, checks it against a second resolution and compiles seven **production-mode** controllers. It never contacts a cluster. All identifiers, pins and source revisions are examples. Do not promote the generated artifacts.

| Target | Namespace owner | Address | Replicas |
|---|---|---|---|
| qa | QA | shop.qa.example.com | 1 |
| stg-eu | staging EU | shop.eu.staging.example.com | 2 |
| stg-us | staging US | shop.us.staging.example.com | 3 |
| preprod | pre-production | shop.preprod.example.com | 3 |
| prod | production | shop.example.com | 6 |
| pr-142, pr-143 | isolated lifecycles on preview-01 | see the calculated names in plan.json | 1 each |

Inspect `work/first-matrix/stg-us/source/apsides.target.ts` and compare the sibling directories' `review.json` files. Each target gets a canonical source lock incorporating its own stable facts. Observation timestamps, node counts, tokens, other clusters and the signing key stay out of that module. The generated binding pins the signed local safety input. The controller requests a Service and a Deployment. A route in the review is a request to a separately authorized owner.

## Operator workflow

1. Establish a protected platform inventory independently of the application checkout. The demo's `platform_fixtures` shows the schema. Verify the API endpoint and CA file digest, kube-system namespace UID, control namespace, application namespace and empty projection UIDs, DNS suffix, allowed ingress classes and TLS profiles. Pin the publisher's raw Ed25519 public key in standard base64. Evaluate any output from `aps fleet inspect --object profile-candidate.json` as untrusted until independently checked. A new profile UID or revision requires re-enrollment.
2. The collector needs named GET access to the platform ConfigMap and kube-system namespace. Exchange a short-lived identity externally. For each binding, run `aps fleet capture --platform platform.json --cluster stg-eu --ca ca.pem --token-file reader.token --signing-key collector.der > snapshots/stg-eu.json`. The protected collector's PKCS#8 key signs evidence. It grants no Kubernetes access. Keep private keys and tokens out of the reviewer workspace and logs.
3. Run `aps fleet resolve --catalog examples/fleet/catalog.json --platform platform.json --snapshots snapshots > plan.json`. Review all target identities, overlays, input digests, dependencies and routes. Repeat collection and run `aps fleet triage` with the same flags and `--previous plan.json`. Missing evidence blocks resolution. A target removed from an earlier plan requires separate retirement.
4. In an unprivileged worker, run `aps fleet compile --plan plan.json --target stg-eu --source examples/fleet/program.tsx --output work/stg-eu`. Set the application source's `lockDigest` to `sha256:` followed by the lower-case SHA-256 of the original `apsides.lock.json` file, including its trailing newline. The original lock must cover each human-authored import. Leave the generated target import out of the source lock. Compilation checks the domain, binding, image, replica count, Service and public URL. A compiled plan supplies review material and carries no deployment authority.

For a real repository replace the example application, source pins and inventory together. Use independent release and preview inventories when their freshness and approval schedules differ. A resolution freezes **all** members of its inventory. Preview evidence never counts toward production.

## Diagnose a blocked promotion

Use the [wave policy](../../crates/fleet/WAVES.md) and database from the protected coordinator. Collect fresh snapshots first. This command reads the inputs locally and opens SQLite in read-only mode.

```sh
aps fleet diagnose --platform platform.json --catalog catalog.json \
  --snapshots snapshots --policy delivery-policy.json --database /protected/delivery.db
```

* Check `delivery.asOf`, the checkpoint deadline and review expiry. The command refuses an unwitnessed head or a regressed clock. It cannot update the durable clock or mint a ticket. A zero exit status means a diagnostic report was produced.
* Compare `plan.state` with `delivery.planDigest`. A matched plan describes build identity. Health is separate. A changed plan lists affected inputs, candidates, enrollment or review context by target. Compare `reviewedDestination` with `plan.targets.<id>.destination` for each key in `retirementReviewRequired`. A removed target, changed stage, new preview lifecycle or replacement namespace or projection UID requires a retirement decision even when the key is unchanged. Never delete by name alone. `platformValid` covers validation at `asOf`. `enrollmentMatchesPolicy` also checks the repository, application, pinned targets and custody key separation. Review cluster changes separately through the enrollment digest.
* Check `clusters` for rejected or missing snapshots. An unresolved plan has no fresh targets. Current signed samples show capture and observation ages, expiry, profile revision and ready versus total nodes. Small negative ages reflect allowed clock skew. Use [placement evidence](../../crates/fleet/PLACEMENT.md) for actual scheduling decisions.
* Under `delivery.targets`, inspect the lifecycle, pending age, interrupted phase, recorded and reviewed generation, health deadline, `observationDifferences`, `unverifiedPredecessors` and `hold`. A failed probe only reports differing field names. A committed generation can lack current health. A matched sample can outlive review or preview authority, so inspect the hold separately. `reviewedPredecessorGeneration` is the expected baseline for an upgrade. Only `recordedGeneration` comes from an activation receipt, and it can be absent during a replacement. A recovered generation needs a new review. An unchanged retained generation needs fresh read-back.
* For a changed staging hostname, compare the two entries in `plan.targets`. Check the ingress class, TLS profile, namespace, replica count and winning source. One stage can host clusters with different values. Before resuming a job, collect fresh [rollback evidence](../../crates/fleet/RETENTION.md) and follow the [interruption procedure](drill/RECOVERY.md).

The report combines a witnessed point in time with supplied discovery evidence. It makes no live API calls. Neither an empty hold nor matched health authorizes an effect. Use the protected deployment path to recheck all authorities and the actual registry.
