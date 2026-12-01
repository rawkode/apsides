# CloudNativePG and PostgREST demo

Start with a database, add an API that retains its database declaration, then
change live inputs and watch the API react. [The initial program](initial/program.tsx)
owns the CNPG `Cluster` and API ConfigMap; [the upgraded program](program.tsx)
retains them and adds PostgREST, its Service and observed inputs.

The API consumes ConfigMaps and CNPG's `database-app` Secret in the cluster.
Its database URI uses `secretKeyRef`; Secret values never enter the authored
program or compiled IR.

## 1. Author with imported CNPG types

Run from the repository root, using a new project directory:

```sh
cuenv task build
target/debug/aps init --directory work/cnpg-authoring

target/debug/aps crds fetch \
  --url https://raw.githubusercontent.com/cloudnative-pg/cloudnative-pg/v1.30.0/config/crd/bases/postgresql.cnpg.io_clusters.yaml \
  --kind Cluster \
  --version v1 \
  --output work/cnpg-authoring/.aps/crds/cnpg.ts
```

Open `work/cnpg-authoring` in your editor. The scaffold includes `deno.json`,
`tsconfig.json`, a source lock and the local SDK. For VS Code with Deno, install
the Deno extension and enable it for this workspace.

Import `Cluster` into `program.tsx` and demonstrate completion inside `spec`
and `storage`:

```tsx
import { Cluster } from "./.aps/crds/cnpg.ts";

<Cluster
  metadata={{ name: "database", namespace: "default" }}
  deletionPolicy="orphan"
  spec={{ instances: 1, storage: { size: "1Gi" } }}
/>
```

The module also exports `ClusterSpec`. Hover descriptions come from the CRD;
misspelled fields and incorrect types produce editor diagnostics.
`cuenv task authoringEditorCheck` tests this through the actual Deno language
server. See [custom resource authoring](../../docs/guides/custom-resources.md)
for the full workflow. Generated `.aps/` files stay ignored.

To compile the complete checked-in API example:

```sh
cuenv task cnpgTypes

target/debug/aps lock \
  --source examples/cnpg/program.tsx \
  --modules examples/cnpg/.aps/crds/cnpg.ts

deno check --config examples/cnpg/deno.json examples/cnpg/program.tsx

target/debug/aps compile \
  --source examples/cnpg/program.tsx \
  --output work/cnpg-compiled
```

Use a fresh compile output directory. Refresh the lock after changing source
or generated types. [Initial-version instructions](initial/README.md) cover the
database-only program. An installed [CLI bundle](../../docs/reference/CLI-DISTRIBUTION.md)
provides these commands as `aps`.

## 2. Deploy the database, then upgrade to the API

Deploy to a disposable kind cluster from the repository root. `aps deploy`
needs podman or Docker with the pinned builder and runtime base images pulled,
and cargo-cyclonedx 0.5.9 on `PATH`; see
[build and deploy](../../docs/guides/build-and-deploy.md#deploy).

```sh
kind create cluster --image kindest/node:v1.34.3@sha256:08497ee19eace7b4b5348db5c6a1591d7752b164530a36f855cb0f2bdcbadd48
```

Install the CloudNativePG operator first. The programs manage a CNPG
`Cluster`, and `aps deploy` refuses a program whose APIs the cluster does not
serve:

```sh
kubectl apply --server-side \
  -f https://github.com/cloudnative-pg/cloudnative-pg/releases/download/v1.30.0/cnpg-1.30.0.yaml
kubectl -n cnpg-system rollout status deployment/cnpg-controller-manager --timeout=300s
```

Deploy the [database-only version](initial/README.md) (after
`cuenv task cnpgInitialTypes`):

```sh
target/debug/aps deploy --source examples/cnpg/initial/program.tsx
kubectl -n apsides-system rollout status deployment/apsides-database-demo --timeout=120s
kubectl -n default wait cluster.postgresql.cnpg.io/database --for=condition=Ready --timeout=600s
```

The controller creates the database and seeds two `messages` rows; there is no
API Deployment yet.

The API version observes the `api-settings` ConfigMap, which it never
manages, and the `database-app` Secret CNPG creates for the database. Create
the ConfigMap, then deploy the API version over the same domain (after
`cuenv task cnpgTypes`):

```sh
kubectl -n default create configmap api-settings --from-literal=PGRST_DB_MAX_ROWS=100
target/debug/aps deploy --source examples/cnpg/program.tsx
kubectl -n apsides-system rollout status deployment/apsides-database-demo --timeout=120s
kubectl -n default rollout status deployment/database-api --timeout=300s
```

The controller's Roles widen to the API version's capabilities and the
database declaration stays unchanged. Check that PostgREST serves the seeded
rows using the CNPG Secret:

```sh
kubectl -n default port-forward service/database-api 8080:80
# In another terminal:
curl --fail http://localhost:8080/messages
```

Then change the live inputs and watch the API react:

1. **ConfigMap reaction:** change `PGRST_DB_MAX_ROWS` in `api-settings` from
   `100` to `1`. The API gets a new Pod and rollout revision while its
   Deployment UID stays the same, and `/messages` returns one row: the response
   limit changed, not the database content.

   ```sh
   kubectl -n default patch configmap api-settings --type=merge -p '{"data":{"PGRST_DB_MAX_ROWS":"1"}}'
   ```

2. **Secret reaction:** adding an unused key to `database-app` triggers another
   rollout with working database access. This demonstrates a Secret-data
   reaction, not password rotation.

The example uses `deletionPolicy="orphan"` for its resources. That protects the
intended resource lifecycle; it is not a database backup. `kind delete cluster`
removes the cluster with its demo data.
