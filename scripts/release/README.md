# Linux CLI release

The [manual workflow](../../.github/workflows/release.yml) stages a Linux x86-64 distribution. It does not push a container, create a tag, publish a GitHub Release, deploy to a user cluster or sign application controllers. It uploads build evidence and, if approved, two GitHub artifact attestations and a signed Actions artifact. Public repositories use the public Sigstore infrastructure. Check repository visibility and plan support before enabling attestations.

## Required controls

- Protect `rawkode/apsides` main, require review of workflows and packaging code, and configure the **cli-release** GitHub environment before dispatch. Restrict it to protected main deployments, require independent reviewers, disallow self-review and disable bypass. A workflow reference alone cannot configure those settings. GitHub can create an unprotected environment if it is absent.
- Use a hosted Ubuntu 24.04 runner with Docker, Landlock, sufficient space for the acceptance builds and pinned container images, and a current GitHub CLI supporting the verification flags below. Use the default read-only token except for attestation and OIDC permissions in the final job.
- Dispatch only from protected main. Review the workflow commit, matching rebuild digest, acceptance receipt and scenario reports before approving the environment. If main advanced, any job was retried in isolation, a report is missing or cleanup failed, run the full workflow again. The signing job independently checks a short-lived signature even if the GitHub environment was created without required reviewers.

Before staging, each runner fetches the locked dependencies and runs the [Linux relocation test](../../docs/reference/CLI-DISTRIBUTION.md#linux-relocation-test) against its packaged CLI. The two shop compilations must match file for file, including all twelve handler bundles. After moving the artifact, the runner verifies it, checks that every local dependency resolves inside it and builds the controller with the pinned V8 archive and `cargo build --frozen`. A failed check stops staging. This test keeps the original checkout readable.

Each builder records the SHA-256 digest of the standalone test controller in its job summary. The comparison job rejects a missing, malformed or mismatched digest. Signing also requires the two job outputs to agree. The host binary is a reproducibility check and stays outside the CLI archive. The separate acceptance job builds the production-mode controller images.

Two clean runners build the distribution and generate normalized archives and CycloneDX 1.6 JSON. The independent job checks out the same commit under `rebuild/` to detect path-dependent output. The [Rust wrapper](rustc.sh) remaps staged source and registry paths. Packaging selects the wrapper through `RUSTC_WRAPPER` because Cargo uses the absolute path of a workspace wrapper when computing crate identities. Both stage manifests must match byte for byte. Each binds the commit, workflow, run, attempt, archive and SBOM. The inventory covers Cargo and npm lock entries including optional, development and non-host dependencies. It also identifies the executable and full verified asset manifest. It is not a runtime-only dependency analysis, vulnerability assessment or inventory of host libraries.

The acceptance job downloads only the candidate artifact ID from this run. It checks digests before extraction, validates the asset tree, regenerates the SBOM and passes the relocated executable to `acceptance-prepare --aps`. Eleven native kind scenarios exercise this distribution with the suite's ephemeral **test** trust authority. Every scenario must report exactly its expected check names, a nonempty evidence object for each successful check and confirmed cluster removal. The job then compares the tested binary and assets with the pristine archive again. Optional GitOps integrations, other architectures and production identities need separate qualification.

For the shop, [the receipt checker](shop_evidence.py) reconstructs both expected response digests from each Pod UID and the public flags. It checks all twelve input and output version pairs, the single rollout, stable replicas during restart and a fresh checkpoint from the same replacement writer. This checks report consistency. The producing job remains responsible for observing the cluster.

The signing job takes no checkout and executes no candidate files. It checks main again, requires all eleven receipt hashes and matches the tested binary digest to the staged SBOM, then verifies independent approval and generates GitHub Sigstore SLSA provenance over all five files and a CycloneDX attestation on the archive. It verifies both bundles before retaining the result. These are CLI distribution attestations. The separate `aps verify-release` command validates a controller's own `release.json`, compiler policy and signer trust.

## Approve one run

**Signing is disabled until a reviewed workflow change pins the public key.** A release custodian supplies a dedicated Ed25519 public key in DER SubjectPublicKeyInfo format. Maintainers check its SHA-256 fingerprint (`openssl dgst -sha256 approver.der`) with the custodian over an independent channel. Pin its one-line base64 representation (`openssl base64 -A -in approver.der`) in the `trusted_approver_der` literal of the isolated signing step. Rotation requires the same review. Clearing the pin disables signing. Give consumers the public key independently, along with its approved commit range.

Keep the private key outside Actions and off the build runners. The operator delivering an approval through the environment cannot change the trust root there. Protect workflow changes independently from environment administration. A maintainer who can unilaterally replace the workflow could also change its approval logic.

While the signing job waits for approval, obtain `RUN`, `ATTEMPT` and the full `COMMIT` from the protected run. From a trusted checkout use a fresh directory and download the exact artifacts. Compare the manifest and receipt SHA-256 values to the acceptance job summary and the two matching build outputs. Review the eleven reports and confirm the intended changes. Never execute the candidate on the signing workstation.

```bash
set -euo pipefail
review=$(mktemp -d)
gh run download "$RUN" --repo rawkode/apsides -n "unsigned-$RUN-$ATTEMPT" -D "$review/dist"
gh run download "$RUN" --repo rawkode/apsides -n "accepted-$RUN-$ATTEMPT" -D "$review/dist"
gh run download "$RUN" --repo rawkode/apsides -n "acceptance-$RUN-$ATTEMPT" -D "$review/results"
sha256sum "$review/dist/manifest.json" "$review/dist/acceptance.json"
```

After approving the evidence, issue a token with Python 3.11+ and OpenSSL 3. This command checks hashes and report contents before signing.

```bash
python3 scripts/release/approval.py --dist "$review/dist" --commit "$COMMIT" \
  --run "$RUN" --attempt "$ATTEMPT" approve --reports "$review/results" --private-key "$REVIEW_KEY"
```

Put that public token into the **cli-release environment** variable `APSIDES_CLI_APPROVAL` before releasing the waiting job. Keep that variable unset at repository and organization level. The token binds the protected workflow, commit, run, attempt, stage and receipt. The job reconstructs the payload and checks the signature and 15-minute lifetime immediately before authorizing attestation. A retried attempt needs its own matching builds, acceptance and approval. A missing variable, stale run or approval for different bytes blocks signing. The workflow does not provision environment controls or keys.

## Verify a download before extracting

Use a trusted GitHub CLI and obtain `COMMIT`, `RUN`, `ATTEMPT` and the reviewer public key independently from the approved release. In the downloaded artifact directory, run the following in Bash.

```bash
set -euo pipefail
trust=(--repo rawkode/apsides --deny-self-hosted-runners
       --cert-identity https://github.com/rawkode/apsides/.github/workflows/release.yml@refs/heads/main
       --cert-oidc-issuer https://token.actions.githubusercontent.com
       --source-ref refs/heads/main --source-digest "$COMMIT" --signer-digest "$COMMIT")
for file in aps-linux-amd64.tar.gz aps.cdx.json manifest.json acceptance.json approval.json; do
  gh attestation verify "$file" --bundle provenance.sigstore.jsonl \
    --predicate-type https://slsa.dev/provenance/v1 "${trust[@]}"
done
gh attestation verify aps-linux-amd64.tar.gz --bundle sbom.sigstore.jsonl \
  --predicate-type https://cyclonedx.org/bom "${trust[@]}"
test "$(sha256sum manifest.json | cut -d' ' -f1)" = "$(jq -er .stage acceptance.json)"
test "$(jq -er .commit manifest.json)" = "$COMMIT"
python3 "$TRUSTED_CHECKOUT/scripts/release/approval.py" --dist . --commit "$COMMIT" \
  --run "$RUN" --attempt "$ATTEMPT" verify --public-key "$APPROVER_DER"
for file in aps-linux-amd64.tar.gz aps.cdx.json; do
  test "$(sha256sum "$file" | cut -d' ' -f1)" = "$(jq -er --arg file "$file" '.sha256[$file]' manifest.json)"
done
```

Use an independently trusted checkout for the verifier. The signed approval records admission time. Verify provenance for `approval.json` first so the time comes from the protected workflow. Verification checks the lifetime at that recorded decision. An older release still needs a separate decision before deployment.

## Local checks

```sh
python3 tests/test_package_cli.py
python3 tests/test_release_workflow.py
actionlint .github/workflows/release.yml
```

The local gate tests exercise unlisted files, linked bundles, external path dependencies, modified packages, substituted SBOMs, workflow replay, incomplete acceptance and the signer's preflight without requesting credentials. To run the full relocation test separately, follow the [Linux setup](../../docs/reference/CLI-DISTRIBUTION.md#linux-relocation-test) in a fresh checkout with a verified `RUSTY_V8_ARCHIVE`. These checks do not demonstrate hosted release reproducibility, live kind results or an issued signature.
