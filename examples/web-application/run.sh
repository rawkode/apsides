#!/usr/bin/env bash
# Guided demo: deploy the web-application example to a disposable kind cluster
# with `aps deploy`, then watch the controller react to input changes.
#
# Each step prints what it is about to do and the command it runs, then waits
# for Enter. Run from anywhere:
#
#   examples/web-application/run.sh
#
# Needs Docker or podman, kind, kubectl, deno, python3, cargo-cyclonedx 0.5.9,
# and the pinned builder and runtime base images (the first step checks).
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$ROOT"

CLUSTER="${APSIDES_DEMO_CLUSTER:-apsides-demo}"
CONTEXT="kind-${CLUSTER}"
NODE_IMAGE="kindest/node:v1.34.3@sha256:08497ee19eace7b4b5348db5c6a1591d7752b164530a36f855cb0f2bdcbadd48"
SOURCE="examples/web-application/program.tsx"
APS="$ROOT/target/debug/aps"
K=(kubectl --context "$CONTEXT")

bold=$'\033[1m' dim=$'\033[2m' cyan=$'\033[36m' green=$'\033[32m' reset=$'\033[0m'

step() {
  printf '\n%s━━ %s%s\n' "$bold$cyan" "$1" "$reset"
  shift
  for line in "$@"; do printf '   %s\n' "$line"; done
  printf '%s   [Enter] to continue%s ' "$dim" "$reset"
  read -r _
}

run() {
  printf '%s$ %s%s\n' "$green" "$*" "$reset" >&2
  "$@"
}

revision() {
  "${K[@]}" -n production get deployment api \
    -o jsonpath='{.metadata.generation} {.spec.template.metadata.annotations.apsides\.dev/revision}'
}

wait_for_new_revision() {
  local before="$1" now
  for _ in $(seq 1 30); do
    now="$(revision)"
    if [[ "$now" != "$before" ]]; then
      printf '   generation/revision: %s\n' "$now"
      return
    fi
    sleep 1
  done
  printf '   revision did not change within 30s\n'
}

engine() {
  if [[ -n "${APSIDES_CONTAINER_ENGINE:-}" ]]; then
    printf '%s' "$APSIDES_CONTAINER_ENGINE"
  elif command -v podman >/dev/null; then
    printf podman
  else
    printf docker
  fi
}

# ---------------------------------------------------------------------------

step "Check prerequisites" \
  "aps builds a native controller image locally and imports it into kind," \
  "so it needs a container engine, kind, kubectl and the pinned images."

missing=0
for tool in "$(engine)" kind kubectl deno python3 cargo cargo-cyclonedx; do
  if command -v "$tool" >/dev/null; then
    printf '   ok       %s\n' "$tool"
  else
    printf '   MISSING  %s\n' "$tool"
    missing=1
  fi
done
for image in "$(cat scripts/builder-image/reference)" "$(cat scripts/runtime-base/reference)" "$NODE_IMAGE"; do
  if "$(engine)" image inspect "$image" >/dev/null 2>&1; then
    printf '   ok       %s\n' "${image%%@*}"
  else
    printf '   pulling  %s\n' "${image%%@*}"
    "$(engine)" pull "$image" >/dev/null
  fi
done
if [[ "$missing" -ne 0 ]]; then
  printf '\nInstall the missing tools and run again.\n'
  exit 1
fi

step "Build the aps CLI" "One cargo build of the command-line tool."
run cargo build -q -p cli

step "Create a disposable kind cluster" \
  "Cluster '$CLUSTER'. aps deploys to the current kubeconfig context," \
  "and a kind context means the image is imported straight into the node."
if kind get clusters 2>/dev/null | grep -qx "$CLUSTER"; then
  printf '   cluster %s already exists, reusing it\n' "$CLUSTER"
  run kubectl config use-context "$CONTEXT"
else
  run kind create cluster --name "$CLUSTER" --image "$NODE_IMAGE" --wait 120s
fi

step "Create the program's external inputs" \
  "The program observes a ConfigMap and a Secret it never manages." \
  "Changing either one should roll the workload."
# Rendered client-side and applied, so a rerun on a kept cluster resets the
# demo values instead of failing on objects that already exist.
apply_input() {
  run "${K[@]}" "$@" --dry-run=client -o yaml |
    "${K[@]}" apply --server-side --force-conflicts --field-manager=demo -f -
}
apply_input create namespace production
apply_input -n production create configmap external-settings --from-literal=THEME=blue
apply_input -n production create secret generic database-credentials --from-literal=PASSWORD=demo-only

step "The program" "A TSX program declares the workload and what it reacts to."
run sed -n '1,200p' examples/web-application/api.tsx

step "Preview what aps deploy will apply" \
  "--dry-run compiles the program and prints the controller's manifests" \
  "without touching the cluster: identity, least-privilege RBAC, config, Deployment."
"$APS" deploy --source "$SOURCE" --dry-run | python3 -c '
import json, sys
doc = json.load(sys.stdin)
for item in doc.get("items", []):
    meta = item["metadata"]
    print("   {:<16} {:<45} {}".format(item["kind"], meta["name"], meta.get("namespace", "")))
for item in doc.get("createdIfAbsent", []):
    print("   {:<16} {:<45} {}  (created if absent)".format(item.get("kind", ""), item.get("name", ""), item.get("namespace", "")))
'

step "Deploy" \
  "Compiles the program, builds its controller image (about 5 minutes the" \
  "first time, reused afterwards), imports it into kind, applies everything" \
  "and waits for the controller to become ready."
run "$APS" deploy --source "$SOURCE" >/dev/null
printf '   deployed\n'

step "The controller is running" "One controller Pod in apsides-system, created by aps deploy."
run "${K[@]}" -n apsides-system get deployment,pods

step "The controller created the workload" \
  "The api Deployment and Service in production were created by the controller," \
  "not by aps deploy."
run "${K[@]}" -n production rollout status deployment/api --timeout=120s
run "${K[@]}" -n production get deployment,service,pods

step "Call the workload" "Port-forward the Service and fetch the page."
"${K[@]}" -n production port-forward service/api 18080:80 >/dev/null 2>&1 &
forward=$!
trap 'kill "$forward" 2>/dev/null || true' EXIT
sleep 3
run curl -fsS http://localhost:18080/ | grep -o '<title>.*</title>'
kill "$forward" 2>/dev/null || true

step "React to a ConfigMap change" \
  "Patch THEME. The controller recomputes the Pod template revision from the" \
  "input and rolls the Deployment."
before="$(revision)"
printf '   generation/revision: %s\n' "$before"
run "${K[@]}" -n production patch configmap external-settings --type=merge -p '{"data":{"THEME":"green"}}'
wait_for_new_revision "$before"
run "${K[@]}" -n production rollout status deployment/api --timeout=120s

step "React to a Secret change" \
  "Same for the Secret. The revision is an HMAC, so the Secret value never" \
  "appears on the Deployment."
before="$(revision)"
run "${K[@]}" -n production patch secret database-credentials --type=merge -p '{"stringData":{"PASSWORD":"rotated-demo"}}'
wait_for_new_revision "$before"
run "${K[@]}" -n production rollout status deployment/api --timeout=120s

step "Deploy again" \
  "Nothing changed, so the build is reused and the controller is not restarted."
start=$SECONDS
run "$APS" deploy --source "$SOURCE" >/dev/null
printf '   redeployed in %ss\n' "$((SECONDS - start))"
run "${K[@]}" -n apsides-system get pods

printf '\n%s━━ Clean up%s\n' "$bold$cyan" "$reset"
printf '   Delete the kind cluster %s? [y/N] ' "$CLUSTER"
read -r answer
if [[ "$answer" == [yY]* ]]; then
  run kind delete cluster --name "$CLUSTER"
else
  printf '   Kept. Remove it later with: kind delete cluster --name %s\n' "$CLUSTER"
fi
