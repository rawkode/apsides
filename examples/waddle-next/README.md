# Waddle Next release for Flux

The [server release job](https://github.com/waddle-social/waddle/blob/5c58b27c65dec022f21570bc214633f773ac2659/server/env.cue)
publishes a [single ConfigMap](https://github.com/waddle-social/waddle/tree/5c58b27c65dec022f21570bc214633f773ac2659/infrastructure/waddle.cloud/gitops/waddle-next-server-image).
Flux watches it for changes and substitutes the server and three extension
digests into a separate release. The operator owns the resulting workload.
This program produces the ConfigMap with its original name, namespace, labels
and substitution keys. It leaves the Waddle production root suspended.

## Try it offline

Use the repository's built CLI and Bun workspace. The checked-in coordinates
are **synthetic test inputs**. Never publish them to a shared registry.

```sh
set -eu
aps="$PWD/target/debug/aps"
work=$(mktemp -d)
"$aps" compile --source examples/waddle-next/program.tsx --output "$work/artifact"
"$aps" lint --artifact "$work/artifact" --profile gitops
"$aps" render --artifact "$work/artifact" --directory "$work/stage"
kubectl kustomize "$work/stage"
```

The directory contains only `kustomization.yaml` and `resources.yaml`. Keep the
JSON receipt outside it. It binds both file hashes to the verified plan.

## Connect the release job

Keep the job's image resolution, revision, operator rollout, observer release
and provenance checks. Replace the step that edits the ConfigMap template.
In a clean Apsides checkout, supply the five values already resolved by
`publishWaddleNextServerImage`. Use a fresh working directory.

```sh
set -eu
aps="$PWD/target/debug/aps"
work=$(mktemp -d)
project="$work/project"
mkdir "$project"
"$aps" compile --source examples/waddle-next/program.tsx --output "$work/base"
cp examples/waddle-next/program.tsx examples/waddle-next/apsides.lock.json "$project/"
jq -n \
  --arg FULL_SHA "${FULL_SHA:?}" \
  --arg DIGEST "${digest:?}" \
  --arg AI_CHATBOT_DIGEST "${ai_chatbot_digest:?}" \
  --arg GITHUB_DIGEST "${github_digest:?}" \
  --arg JEV_JUDGMENTS_DIGEST "${jev_judgments_digest:?}" \
  '$ARGS.named' > "$project/release.values.json"
"$aps" lock --source "$project/program.tsx" --refresh --values-only
"$aps" compile --source "$project/program.tsx" --output "$work/artifact"
"$aps" lint --artifact "$work/artifact" --profile gitops
stage="$work/stage"
"$aps" render --artifact "$work/artifact" --profile gitops --directory "$stage" \
  --base "$work/base" --parameters examples/waddle-next/publication.parameters.json > "$work/receipt.json"
kubectl kustomize "$stage" > "$work/review.yaml"
```

Protect the original checkout, base artifact and
[five permitted fields](publication.parameters.json) independently from the
build's release inputs. The map covers only the release ConfigMap. The
full [inventory map](../../compatibility/gitops/waddle.parameters.json)
also checks substitutions on the WaddleServer. Keep the job's final
object checks. Its Flux push can use `$stage`
with the original repository URL and `main@sha1:${FULL_SHA}` revision. The
program checks the complete commit ID and rejects missing, malformed or
all-zero digests. These checks cannot prove that the images exist or that
a build was authorized. Keep those decisions with the publishing pipeline.

Run `cuenv task gitopsTest` for the [complete rehearsal](../../docs/guides/gitops.md).
It compares both revisions to the pinned templates, publishes both to the
same tag on a temporary loopback registry and retrieves both by digest.
Flux source-controller and kustomize-controller reconcile that tag on a
private Kubernetes API. The rehearsal requires the expected artifact digest,
a ready Kustomization and the same release ConfigMap UID at each step.

Keep the `reconcile.fluxcd.io/watch: Enabled` label. The consumer watches
this ConfigMap and reads it through `postBuild.substituteFrom`. In the lab
the consumer's own source stays fixed. Flux must reconcile all 21 downstream
objects after each release change without replacing any of them. The test
checks the WaddleServer generation and all extension digests on promotion
and rollback. An independent read-only Flux build checks the same result.

The [rehearsal](../../docs/guides/gitops.md#academy-and-waddle-rehearsal)
isolates API convergence from workload health. Keep the upstream dependencies
and readiness checks in production. Verify operator status and traffic before
changing any deployment.
