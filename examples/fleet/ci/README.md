# Protected GitHub Actions deployment example

[The reusable workflow](../../../.github/workflows/fleet-deploy.yml) has only a
`workflow_call` trigger. This repository contains no caller that activates it. It runs
one independently reserved target. It does not choose a release, compile code, publish
a profile, authorize deployment, sign a receipt or start the next wave.

## Trusted caller

An application platform team would place a reviewed caller at
`.github/workflows/rollout.yml` in its protected application repository. This example
illustrates one staging target. Replace the deliberately non-resolving SHA with the full
reviewed commit and pin that same workflow path and SHA in the
[GitHub identity policy](../../../crates/fleet/IDENTITY.md).

```yaml
name: Roll out an approved staging target
on:
  push:
    branches: [main]
permissions: {}
jobs:
  staging-eu:
    permissions:
      id-token: write
    uses: rawkode/apsides/.github/workflows/fleet-deploy.yml@0000000000000000000000000000000000000000
    with:
      stage: staging
      target: stg-eu
```

Use dedicated, protected jobs to hand off the remaining targets. Express the reviewed
dependencies in the caller and enforce them independently in the wave journal. In particular,
wait for QA before both staging jobs, require both before pre-production, and require
a separately signed approval before production. Never use a PR head as privileged source.
A preview request must originate from the same protected branch and refer only to an enrolled
preview lifecycle. The reusable job rejects manual dispatch, forks and all PR events.

## Platform enrollment

1. Protect `main`, both workflow files and the runner image. In the caller repository set
   the nonsecret repository variable `APS_FLEET_CALLER_ID` to its positive numeric repository
   ID. The GitHub-hosted filter has empty permissions. It requires that exact ID, a push to
   protected main, a non-fork repository, the exact caller path and matching workflow and
   source SHAs. It accepts only a DNS label target and one of `qa`, `staging`,
   `pre-production`, `production` or `preview`.
2. Pre-create the corresponding environments in the **caller** repository. Restrict
   deployments to protected main, require independent review and disable bypass. Set
   `APS_FLEET_ENABLED` to `enabled-staging` for staging or `enabled-<stage>` for each other
   authorized stage. Set `APS_FLEET_CLI_SHA256` to the 64 lowercase hex digits of the
   approved Linux CLI executable. Keep both variables exclusively at environment scope.
   An automatically created or unconfigured environment must receive neither value.
   These public switches cannot prove environment protections. Audit GitHub settings
   independently and keep provider and journal authorization mandatory.
3. Restrict the `apsides-protected-fleet` runner group to authorized repositories and the
   approved reusable workflow at its exact SHA. Only ephemeral, non-root Linux x64 runners
   with a trusted Python 3.11+ installation at `/usr/bin/python3` may join. Exclude PR jobs,
   shared workspaces, ambient Kubernetes or registry credentials and untrusted startup hooks.
   Restrict network access to GitHub Actions, the enrolled provider and required protected
   platform services. The privileged job has only `id-token: write`. It has no checkout,
   third-party actions, inherited secrets, restored caches or artifact downloads.
4. Independently verify the released CLI distribution and install it read-only under
   `/opt/apsides/fleet/v1`. Its executable is `bin/aps`. The file `aps.sha256` contains
   the same bare hex digest pinned in the environment. Install this exact reviewed
   [launch.py](launch.py) beside that file. The workflow pins its SHA-256 directly.
   Protect the installation and its ancestors with root ownership and no group or world
   writes. Update the workflow pin and rerun the tests whenever the launcher changes.
5. Keep durable inventory, wave and barrier journals on protected local storage with a
   single coordinated owner. Provide isolated worker access to the correct existing store.
   Never copy a stale SQLite snapshot to a fresh runner. Preserve WAL files, monotonic clock
   state and independent witnesses. Keep approval, observation, barrier and recovery signing
   keys outside the job. The deployment account must have only the local permissions needed
   for its target, inventory and CLI journal operations.

## Reservation and credential handoff

The scheduler obtains the repository ID, run ID, attempt and target from the trusted GitHub
job. Hold the protected environment until the reservation is ready. For each attempt the
scheduler must independently verify the application revision, signed release, resolved target,
profile and signer policy, obtain the required review and reserve the exact wave ticket with
executor `github-<run-id>-<attempt>`. Anchor the new journal head. Reserve the matching
[activation permit](../../../crates/fleet/FENCE.md) and verify any required predecessor fence
and drain. Preserve the binding between the reservation and a single protected runner.

Use the following runner layout. The scheduler provisions the files and directories. The
workflow accepts no path input. All descriptor paths must be absolute and free of symlinks.

```text
/opt/apsides/fleet/v1/
  launch.py
  aps.sha256
  bin/aps
/var/lib/apsides/fleet/
  inventory.db
  runs/<repository-id>/<run-id>/<attempt>/<target>/
    context.json
    identity.json
    ticket.json
    retention.json
    private/                 empty persistent attempt directory, runner-owned 0700
/run/apsides/fleet/<repository-id>/<run-id>/<attempt>/<target>/
                             empty private tmpfs directory, runner-owned 0700
```

The [activation descriptor](../../../crates/cli/src/commands/fleet/activation.rs) names
`platform`, `catalog`, `snapshots`, `placement`, `retention`, `release`, `ticket`, `wavePolicy`, `waveDatabase`,
`fencePolicy`, `fenceDatabase`, `activationPermit`, `identityPolicy`, `providerCa`,
`idTokenFile` and `clusterCa`. The permit is an ID. `retention` points to a [freshly signed restore report](../../../crates/fleet/RETENTION.md) for the exact ticket, release and any predecessor. `placement` points to [fresh signed placement evidence](../../../crates/fleet/PLACEMENT.md) for this ticket, outside the release. Set `identityPolicy` and `ticket`
to the two corresponding files beside the descriptor. Set `idTokenFile` to
`subject.jwt` in the private tmpfs directory. All other paths must already exist under
`/var/lib/apsides/fleet`. Use independent immutable sources for the signed release directory,
snapshot directory, policy files and CA pins. The launcher forwards only the protected
inventory path and fixed process settings to the CLI.

Use the exact branch, repository and owner IDs, actor, SHA, `push` event,
`self-hosted` runner, caller and reusable workflow claims from the approved job. The
purpose is `deploy`. The launcher requests the single audience
`urn:apsides:<clusterBinding>:<target>:<domain>:<namespace>:deploy` through the runner's
one-job HTTPS OIDC channel. It requires an `.actions.githubusercontent.com` endpoint,
refuses redirects and never puts credentials in command arguments or logs. It writes the
fresh compact JWT with private permissions and removes it after the CLI returns. The
[exchange](../exchange/README.md) independently authenticates the identity and provider.

## Completion and recovery

The launcher checks the anchored pending ticket, any production approval and a successful
`aps fleet preflight --context <protected-path>` before requesting OIDC. It writes an exclusive
`private/started` marker and invokes `aps fleet deploy --context <protected-path> --placement-digest <digest> --retention-digest <digest>`
once. It binds the preflight result to the exact pending ticket and checks the earliest authorization,
approval, placement and rollback evidence deadline after saving the marker, after TLS connection and after the token response.
The CLI rechecks the live reservation, permit, placement, rollback evidence, provider, cluster and released artifacts. A matching CLI attempt is written to
`private/attempt.json`. The external observer must verify the live registry, generation,
artifact and route, supply its own signed receipt and fresh health, and complete the required
fence protocol. An independent witness anchors each new journal head.

The job polls `aps fleet waves` status up to 60 times at five-second intervals. It requires
an anchored receipt for the original ticket, release and generation plus current matching
health and TLS evidence. It checks the same head with `aps fleet audit-waves` before success.
The next job must still pass every live predecessor, target and permit check.
GitHub job status cannot grant permission to deploy.

On interruption, drift, uncertainty or timeout, preserve the protected marker, journal and
attempt evidence. Quarantine the runner and destroy its private tmpfs after termination.
An independent operator must establish the actual outcome and drain old writers through the
existing recovery protocol. Do not delete a marker to retry, extend a grant, substitute a new
run for a pending executor or infer success from a CLI exit status. Re-enroll a new attempt
only after the old reservation has been resolved.

When a native transition is unfinished, follow the [interrupted activation procedure](../drill/RECOVERY.md). The replacement attempt requires an independently authorized ticket, permit, restore report and placement report. A new job cannot simply copy its predecessor's files.

## Offline checks

Run from the repository root with Python 3.11+, PyYAML and actionlint 1.7.10.

```sh
actionlint .github/workflows/fleet-deploy.yml
python3 -B -m unittest discover -s examples/fleet/ci -v
```

Recorded locally, actionlint passed and all 14 tests passed. The tests exercise the actual
unprivileged caller filter, launcher hash and descriptor shape, then use synthetic environment
values, mocked HTTPS and a mocked CLI. No workflow, OIDC request or deployment was triggered.
Live GitHub environment configuration, runner isolation, provider enforcement, durable journal
custody and independent observer availability still require platform qualification.
