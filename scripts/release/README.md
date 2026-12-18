# Linux CLI release

The [manual workflow](../../.github/workflows/release.yml) stages a Linux x86-64 distribution. It does not push a container, create a tag, publish a GitHub Release, deploy to a user cluster or sign application controllers. It uploads build evidence and, if approved, two GitHub artifact attestations and a signed Actions artifact. Public repositories use the public Sigstore infrastructure. Check repository visibility and plan support before enabling attestations.

## Required controls

- Protect `rawkode/apsides` main, require review of workflows and packaging code, and configure the **cli-release** GitHub environment before dispatch. Restrict it to protected main deployments, require independent reviewers, disallow self-review and disable bypass. A workflow reference alone cannot configure those settings. GitHub can create an unprotected environment if it is absent.
- Use a hosted Ubuntu 24.04 runner with Docker, Landlock, sufficient space for the acceptance builds and pinned container images, and a current GitHub CLI supporting the verification flags below. Use the default read-only token except for attestation and OIDC permissions in the final job.
- Dispatch only from protected main. Review the workflow commit, matching rebuild digest, acceptance receipt and scenario reports before approving the environment. If main advanced, any job was retried in isolation, a report is missing or cleanup failed, run the full workflow again. No signing step comes before the approval.

Two clean runners build the distribution and generate normalized archives and CycloneDX 1.6 JSON. Both stage manifests must match byte for byte. Each binds the commit, workflow, run, attempt, archive and SBOM. The inventory covers Cargo and npm lock entries including optional, development and non-host dependencies. It also identifies the executable and full verified asset manifest. It is not a runtime-only dependency analysis, vulnerability assessment or inventory of host libraries.

The acceptance job downloads only the candidate artifact ID from this run. It checks digests before extraction, validates the asset tree, regenerates the SBOM and passes the relocated executable to `acceptance-prepare --aps`. Eight native kind scenarios exercise this distribution with the suite's ephemeral **test** trust authority. Every scenario must report exactly its expected check names, a nonempty evidence object for each successful check and confirmed cluster removal. The job then compares the tested binary and assets with the pristine archive again. Optional GitOps integrations, other architectures and production identities need separate qualification.

The signing job takes no checkout and executes no candidate files. It checks main again, requires all eight receipt hashes and matches the tested binary digest to the staged SBOM, then generates GitHub Sigstore SLSA provenance over the four files and a CycloneDX attestation on the archive. It verifies both bundles before retaining the result. These are CLI distribution attestations. The separate `aps verify-release` command validates a controller's own `release.json`, compiler policy and signer trust.

## Verify a download before extracting

Use a trusted GitHub CLI and obtain `COMMIT` independently from the approved release. In the downloaded artifact directory, run the following in Bash.

```bash
set -euo pipefail
trust=(--repo rawkode/apsides --deny-self-hosted-runners
       --cert-identity https://github.com/rawkode/apsides/.github/workflows/release.yml@refs/heads/main
       --cert-oidc-issuer https://token.actions.githubusercontent.com
       --source-ref refs/heads/main --source-digest "$COMMIT" --signer-digest "$COMMIT")
for file in aps-linux-amd64.tar.gz aps.cdx.json manifest.json acceptance.json; do
  gh attestation verify "$file" --bundle provenance.sigstore.jsonl \
    --predicate-type https://slsa.dev/provenance/v1 "${trust[@]}"
done
gh attestation verify aps-linux-amd64.tar.gz --bundle sbom.sigstore.jsonl \
  --predicate-type https://cyclonedx.org/bom "${trust[@]}"
test "$(sha256sum manifest.json | cut -d' ' -f1)" = "$(jq -er .stage acceptance.json)"
test "$(jq -er .commit manifest.json)" = "$COMMIT"
for file in aps-linux-amd64.tar.gz aps.cdx.json; do
  test "$(sha256sum "$file" | cut -d' ' -f1)" = "$(jq -er --arg file "$file" '.sha256[$file]' manifest.json)"
done
```

## Local checks

```sh
python3 tests/test_package_cli.py
python3 tests/test_release_workflow.py
actionlint .github/workflows/release.yml
```

The local gate tests exercise modified packages, substituted SBOMs, workflow replay, incomplete acceptance and the signer's preflight without requesting credentials. A local development-profile archive also completed two relocated compiles with identical IR and rejected a changed asset. These checks do not demonstrate hosted release reproducibility, live kind results or an issued signature.
