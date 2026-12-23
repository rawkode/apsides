---
title: Deploy one application to several environments
description: Resolve signed cluster profiles, inspect the compiled manifests and rehearse an interrupted deployment without a cluster.
---

Suppose EU staging needs two replicas behind an internal ingress and US staging needs three behind a different ingress. Both must serve the same candidate before pre-production can start. A pull request also needs a preview without gaining access to staging.

Apsides separates **what to deploy**, **where it may run** and **how the cluster serves it**. This exercise shows where to check each decision. It uses local test keys and synthetic identities. No cluster credentials are needed. The [production gates](../ROADMAP.md#release-gates) still apply.

The fleet profile checks one application Deployment, its Service and ConfigMaps.
Give shared namespaces, CRDs and other infrastructure their own program and
access policy. Use [a static GitOps release](gitops.md) or `aps deploy` for
those resources. Wait for the platform APIs to be ready before delivering
the application. Keep the fleet identity scoped to its existing responsibilities.

## Build the target matrix

Use the [local compiler prerequisites](../../README.md#local-compiler), Python 3.10 or newer, OpenSSL 3 and jq. From the repository root, use a fresh directory for each run.

```sh
cuenv task install
cuenv task build
mkdir -p work
run=$(mktemp -d "$PWD/work/fleet-guide.XXXXXXXX")
python3 examples/fleet/demo.py --output "$run/shop"
jq -r '.targets | to_entries[] |
  [.key, .value.input.namespace, .value.route.hostname, .value.route.ingressClass,
   .value.input.replicas, .value.replicaOrigin, (.value.requires | join(","))] | @tsv' \
  "$run/shop/plan.json"
```

The [demo](../../examples/fleet/demo.py) creates six cluster profiles, signs their snapshots, resolves the [catalog](../../examples/fleet/catalog.json) twice and checks that the plan is stable. It compiles [one TSX application](../../examples/fleet/program.tsx) for seven targets. The two previews share a cluster. Each has its own lifecycle, namespace and host. The random signing keys change between runs, so compare targets **within** a run.

| Target | Host | Ingress class | Replicas | Prerequisite |
|---|---|---|---:|---|
| `qa` | shop.qa.example.com | internal | 1 | Start the candidate here |
| `stg-eu` | shop.eu.staging.example.com | nginx-internal | 2 | QA |
| `stg-us` | shop.us.staging.example.com | gateway-us | 3 | QA |
| `preprod` | shop.preprod.example.com | internal | 3 | Both staging targets |
| `prod` | shop.example.com | gateway-prod | 6 | Pre-production and separate approval |
| `pr-142` | shop-pr-142-28ec703a0936.preview.example.com | preview | 1 | Its own verified PR lifecycle |
| `pr-143` | shop-pr-143-43ec92eb0a0c.preview.example.com | preview | 1 | Its own verified PR lifecycle |

The staging replica counts come from the clusters. Production and preview counts come from environment intent. Inspect `replicaSources` for the values considered and `replicaOrigin` for the winner. A profile boundary still constrains the result. Deleting a catalog entry cannot authorize deletion of the old workload.

## Trace a value into the manifest

```sh
for site in stg-eu stg-us; do
  jq '{target, requires, route, inputDigest, irDigest, productionReady}' \
    "$run/shop/$site/review.json"
  jq '.resources[] | select(.kind == "Deployment") | .desired.spec |
    {replicas, env: .template.spec.containers[0].env}' "$run/shop/$site/artifact/ir.json"
done
```

Look for `PUBLIC_URL=https://shop.eu.staging.example.com` and `replicas: 2` on EU, then the US URL and three replicas. Both use the `shop-staging` namespace, on different clusters. The compiler adds a locked `source/apsides.target.ts` module. The source only uses the selected target.

```tsx
import { target } from "./apsides.target.ts";

const replicas = target.replicas;
const env = [{ name: "PUBLIC_URL", value: "https://" + target.hostname }];
```

The example declares a Service, a Deployment and a binding ConfigMap. The reviewed `route` asks a separately authorized owner to route that host to `shop:80` with the approved class and TLS profile. The build does not create DNS records, issue certificates or change traffic. `productionReady: false` is intentional.

## Inspect the cluster input

The platform team owns `apsides-system/apsides-environment`. Both entries below are JSON strings in one ConfigMap. This example illustrates the EU fixture. A publisher must supply a fresh observation time.

```yaml
apiVersion: v1
kind: ConfigMap
metadata:
  name: apsides-environment
  namespace: apsides-system
data:
  profile.json: |
    {
      "schemaVersion": 1, "profileRevision": 17,
      "clusterBinding": "stg-eu", "region": "eu",
      "routing": {
        "dnsZone": "eu.staging.example.com",
        "ingressClasses": ["nginx-internal"],
        "defaultClass": "nginx-internal", "tlsProfile": "staging"
      },
      "scaling": {"mode": "fixed", "min": 1, "default": 2, "max": 8}
    }
  observations.json: |
    {
      "profileRevision": 17, "observedAt": "2026-01-02T12:00:00Z",
      "nodesTotal": 5, "nodesReadySchedulable": 4
    }
```

Compare the signed source, compiled target and local safety input.

```sh
jq '.payload | {profile, observation}' "$run/shop/snapshots/stg-eu.json"
jq '.targets["stg-eu"] | {input, replicaSources}' "$run/shop/plan.json"
jq '.inputs[] | {name, namespace, mode}' "$run/shop/stg-eu/artifact/ir.json"
jq '.permissions[] | select(.resource == "configmaps")' "$run/shop/stg-eu/artifact/surface.json"
```

Node counts and timestamps help triage a cluster. They do not enter the generated application module. Even with four eligible nodes, a Pod may have no placement if CPU and memory are available on different nodes. The [scheduler drill](../../examples/fleet/scheduling/README.md) tests that case. A positive preflight still requires actual readiness.

### Move from the demo to enrollment

1. Independently verify the API origin, CA, `kube-system` UID, namespace and ConfigMap UIDs, publisher key, DNS suffix, ingress classes, TLS profiles and replica limits. `aps fleet inspect --object candidate.json` reports an untrusted candidate pin from a Kubernetes read-back. The platform registry must approve it. A ConfigMap cannot add an endpoint or select production.
2. Use the [platform setup](../../examples/fleet/platform/README.md) to protect both source and projection names. The reader needs named GET access. A separate publisher refreshes a signed projection at `shop-staging/apsides-environment`. The native controller checks that local projection against its compiled binding. It needs no access to the **source** profile or Node list. In `apsides-system` the runtime still reads its named activation and policy ConfigMaps and reads and updates its own inventory ConfigMap. Check those exact permissions in `surface.json`.
3. Capture every enrolled cluster with `aps fleet capture`. Resolve using the protected registry, signed snapshots and reviewed catalog. Refresh projections within the [90-second maximum](../../crates/fleet/src/projection.rs). Source and preview deadlines can shorten that window. A stable change requires a [freeze and drain](../../crates/fleet/FENCE.md), a new review and fresh evidence. Never edit the generated module by hand.
4. Separate the offline compiler from the protected deployment job. Configure the [identity policy](../../crates/fleet/IDENTITY.md) independently. The [reusable workflow](../../examples/fleet/ci/README.md) covers one already authorized target. It requires an enrolled provider and short-lived scoped access. A pull request cannot turn on deployment.

## Triage a blocked wave

Run the following immediately after building, while the snapshots are fresh. If they expire, repeat the demo with a fresh directory.

```sh
target/debug/aps fleet triage --catalog examples/fleet/catalog.json \
  --platform "$run/shop/platform.json" --snapshots "$run/shop/snapshots" \
  --previous "$run/shop/plan.json"
```

Expect `planChanged: false`. This compares desired inputs only. To explain a delivery hold against live observations, use [read-only diagnosis](../../examples/fleet/README.md#diagnose-a-blocked-promotion) with a witnessed delivery journal. A successful command can still report a blocked target.

| Observation | Action |
|---|---|
| The EU zone changes during approval | Hold the old plan. Freeze the profile, verify the new pins, recompile and review. Recheck any US generation retained under its original receipt. |
| US returns HTTP 200 with the previous release | Withhold pre-production. Check each replica's loaded configuration, host, TLS identity and candidate digest. |
| A preview is missing from a page of PRs | Query the authoritative lifecycle. Require matching UIDs before [retirement](../../examples/fleet/previews/README.md). |
| An executor disappears during activation | Read back the effect. Obtain independent evidence of stop and drain before resuming. Keep uncertainty blocked. |

### Rehearse interruption and rollback

Use SQLite 3.37 or newer and keep the absolute path in `run`. This drill starts separate CLI processes against a local journal with test signers and a simulated effect owner. Run the audit immediately. Its test checkpoint expires after 85 seconds.

```sh
python3 examples/fleet/drill/fixture.py --output "$run/drill"
target/debug/aps fleet audit-waves --policy "$run/drill/delivery/policy.json" \
  --database "$run/drill/delivery/state.db"
```

Check `replayed` and `anchored`. The [drill](../../examples/fleet/drill/README.md) interrupts US staging, holds the next wave, recovers without redeploying EU and rebuilds the retained source closures. A rollback needs a fresh approval and generation. Restoring an old database or replaying a ticket cannot authorize it.

For the next test, run the [staging traffic exercise](../../examples/fleet/traffic/README.md) or try the [twelve TypeScript decisions](../../examples/reactive/README.md). The [roadmap](../ROADMAP.md) separates API, application and production evidence.
