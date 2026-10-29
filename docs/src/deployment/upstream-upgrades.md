# Upstream releases and runtime upgrades

This page is for operators who review upstream AgentENV and Firecracker releases
and promote runtime changes. It describes `scripts/release/track-upstream.py`,
`scripts/release/provision-lifecycle.py`, `.github/workflows/upstream-releases.yml`,
and `.github/workflows/runtime-lifecycle.yml`, and what each result means.

## Repositories and branches

- Private fork: `preloopdev/AgentENV-private`. Automation never publishes to the
  public `preloopdev/AgentENV` or to an upstream owner (`kvcache-ai`,
  `firecracker-microvm`); the script refuses those targets.
- Integration base: `main` (`--base`, or repository variable
  `UPSTREAM_TARGET_BRANCH`). It is not the repository default branch.
- Default branch: currently `Bnjoroge/storage-design`. Do not change the default
  branch and do not merge `main` into it. The scheduled tracker runs from the
  default branch's copy of its workflow and scripts, so those files must be
  deployed there. Lifecycle workflow changes belong on `main`.
- A `workflow_dispatch` run of the lifecycle workflow is accepted only from the
  default branch, and GitHub starts such runs only when the workflow file exists on
  that branch. Whether to deploy it there is an open decision for the integration
  owner.

## Activation status

Committing these files starts pull-request checks through the preloop control
plane. It does not start the daily tracker schedule: GitHub Actions is disabled at
organization level, and the scheduled workflow is read from the default branch.
Enabling the schedule requires a decision to deploy the tracker workflow and
scripts to that branch. Until then, run the tracker from a shell and run the
lifecycle job through the existing control plane. Do not change organization policy
as part of this work.

Requires Python 3.11 or later. The `ubuntu-latest` runner's `python3` is 3.12.

## Configuration

- `.github/upstream-tracker.json`: target repository, base, lifecycle workflow
  name, and one entry per source. Each source has `repository`, `published_since`
  (inclusive; only stable releases on or after this date are considered), and
  `integrate` (`true` only for AgentENV, which is merged; Firecracker sources are
  provenance-only).
- `identity_pins` and `excluded_tags` (optional, under `firecracker-fork`). A pinned
  patch line is identified by a reviewed commit alone: `patch-v2` is pinned to
  `9fbc98e4`, the patch line the candidate was ported from. No release is bound to it.
  Release metadata (ids, tags, assets, targets) is informational only, never identity.
  `excluded_tags` names release tags that are never recorded. `v1.15.1-patch-v2` is
  excluded: that tag names a nested-KVM line (`95c9c965`), which is not the patch line.
- `.github/upstream-tracker-baselines.json`: exact identity of the already
  deployed `kvcache-ai/firecracker` `aenv-deps` release. An exact match is reported
  as `deployed-baseline`, not as an update. A retagged release or a replaced asset
  is reviewed again.
- `.github/runtime-lifecycle-baseline.json`: independently pinned deployed runtime
  (`1.15.1-patch-v1`): release id, asset id, tag commit, archive SHA-256, and
  executable SHA-256. Do not replace it with `patch-v2`, which is a different
  nested-KVM build.

## Tracker behavior

Each published, non-draft release in a source's window gets a deterministic identity:
source key, release id, and a fingerprint over the peeled tag target and the asset list.
A retag or a replaced asset changes the fingerprint. Releases whose tag is listed in
`excluded_tags` are never recorded. A pinned patch line (`identity_pins`) is recorded as
its own identity: source key, label, and pinned commit only, with no release id and no
assets. The record name is `<release-id>-<fingerprint>` for a release and
`identity-<label>-<fingerprint>` for a patch line. The branch is
`upstream-release/<source>/<record-name>`, and the record is
`.github/upstream-releases/<source>/<record-name>.json`.

| Action | Meaning |
| --- | --- |
| `create-pr` / `opened-pr` | Clean AgentENV integration: the pinned upstream commit is a merge parent of the branch. |
| `create-report-pr` / `opened-report-pr` | Provenance-only draft report PR. Its tree is the target base plus the record, and the base is its only parent. It contains no code. Used for `merge-conflicts`, `requires-manual-review` (protected paths, or no common ancestor), and `requires-fork-integration`. |
| `already-tracked` | A PR for this identity exists (open, closed, or merged). Closed PRs are never reopened. |
| `already-recorded` | The record is already on the base branch. |
| `already-integrated` | The pinned AgentENV commit is already an ancestor of the base. No PR is opened. |
| `deployed-baseline` | The exact deployed `aenv-deps` identity. |
| `error` | One release or one source failed. Others continue; the command exits non-zero. |

Each report record contains the pinned release JSON, the base commit, the
integration status, the protected `paths`, the `conflicts` (paths that do not merge
cleanly against the base), and the `reason`. The report PR body says **No code
included** and lists those paths. Nothing from upstream is pushed in a report.

Integration for AgentENV uses real Git plumbing in a temporary bare repository,
never a checkout or hook. A clean release produces a branch whose parents are the
base and the pinned upstream commit. A conflicting release produces a report whose
tree is the base tree plus the record.

Protected paths are `.github/**`, `scripts/**`, `Makefile`, any `Makefile`,
`tests/**`, any `tests` directory, `e2e/**`, any `e2e` directory, and
`*/e2e-tests/**`. A release that changes any of them is `requires-manual-review`,
and its report is the only thing pushed. The gate enforces the same list.

Firecracker sources never merge upstream code. They open a provenance-only report
(`requires-fork-integration`) that a human must port.

### Read-only discovery

Requires Python 3.11+ and Git 2.38+. Use a token with read access, supplied from the
environment. No command below prints it.

```bash
GH_TOKEN="$(gh auth token)" python3 scripts/release/track-upstream.py --dry-run \
  --repository preloopdev/AgentENV-private --base main
GH_TOKEN="$(gh auth token)" python3 scripts/release/track-upstream.py --dry-run \
  --repository preloopdev/AgentENV-private --base main --source agentenv
python3 -m unittest discover -s scripts/release -p 'test_*.py'
```

The read-only plan performs GET API calls and writes objects into a temporary bare
repository only.

### Publication

Publication creates draft PRs. It runs from the scheduled workflow, or from a
parent-approved manual dispatch with `publish: true`:

```bash
GH_TOKEN="$(gh auth token)" python3 scripts/release/track-upstream.py --publish \
  --repository preloopdev/AgentENV-private --base main --source agentenv
```

The workflow uses only `github.token`, with `contents: write` and
`pull-requests: write`. No personal access token is read. A PR created with
`github.token` does not start `pull_request` workflows, so a tracker PR's lifecycle
checks start only after a person closes and reopens the PR or pushes a commit to its
branch. Branch protection must still require both checks below.

## Merge gate

The `Upstream release safety` job runs `track-upstream.py --safety-check` from the PR
base. For a tracker pull request, it requires all of the following.

Report-only PRs (`requires-manual-review`):

- The PR changes exactly one file: its provenance record. Any other file, including
  code, is rejected.
- The record's release is recomputed from the live release and must equal the
  record, and the file name must match the identity fingerprint.
- The record's base commit is an ancestor of the head.
- The lifecycle checks below must pass on the exact head.

These PRs integrate nothing. The gate confirms only that they carry no code.

Integrations and in-place resolutions (`integrated`, after a human edits the record):

1. The record's source is configured, its SHAs are full 40-character commits, and the
   release is not a draft. Its provenance is recomputed from the live release and
   must equal the record. The file name must match the identity fingerprint.
2. The record's base commit and, for AgentENV, the pinned upstream commit are
   ancestors of the head. Any protected path changed by the PR fails the gate.
3. For Firecracker: the candidate manifest points at a `preloopdev/firecracker`
   release, and the runtime passes the production rules below. For the official source,
   the tracked SHA must equal the contract's `upstream_commit`. For the fork source, the
   record must be a pinned patch-line identity whose commit equals the trusted pin, and
   the lineage must hold by ancestry: the series ends at that commit; each patch is an
   adapted commit and an ancestor of it in `kvcache-ai/firecracker`; each port descends
   from `upstream_commit` and is an ancestor of the candidate source commit in
   `preloopdev/firecracker`. Patch-id equality is not required. The tag is never consulted.
4. The lifecycle workflow file at the head is identical to the base, and a successful
   lifecycle check run (`coexistence`, or its display name `Firecracker runtime
   coexistence`) exists for the exact head, or for the pull request's merge commit
   when preloop reports checks against that ref. The merge commit contains the head
   and is replaced whenever the head changes. Preloop reports checks through the
   checks API, so the gate does not depend on GitHub's Actions runs API.

Non-tracker pull requests are not gated by this job. They are gated by the
coexistence job itself.

### Lifecycle job

`runtime-lifecycle.yml` runs for same-repository pull requests and for
`workflow_dispatch` on the default branch. Its trust boundary is:

- The workflow, Makefile, harness scripts, provisioning code, and gate code come from
  the trusted base checkout (the PR base, or the default branch for dispatch).
- Only the under-test `server`, `aenv`, and `uvm-ublk-daemon` binaries are built from
  the PR head. That build step has no secret and no token.
- The candidate checkout is created after provisioning and keeps no credentials.
- `make test-runtime-coexistence` runs from the trusted checkout with
  `AENV_TEST_BUILD_DIR` pointing at the candidate binaries, and with
  `AENV_TEST_DEPS_MANIFEST` pointing at the under-test manifest (the candidate's for
  PR runs, the trusted checkout's for dispatch).
- The under-test `server --setup-only` installs the bundled kvm release at
  `<deps>/firecracker/<version>/firecracker`, where `<version>` is
  `[firecracker.kvm].version` in that manifest. The harness requires that file and
  checks its SHA-256 against `executable_sha256.x86_64` in the same manifest, so the
  manifest must carry that entry. A missing entry fails the run by design.
- Repository secrets are not referenced. The only token is `github.token`, with
  `contents: read`, `checks: read`, and `attestations: read`, and it is exposed
  only to the trusted provisioning step.
- The first pull request that installs this automation has no verifier on its
  trusted base, so the safety job detects that single bootstrap state and skips
  itself. Later candidates cannot remove the verifier because the base is `main`.

Residual risks (accepted, documented):

- A same-repository `pull_request` run uses the workflow file from the PR merge ref.
  A PR that edits the lifecycle workflow therefore runs its own definition before the
  safety job rejects the change. Such a run can reference repository secrets. Keep
  repository secrets out of this repository, or move the gate behind environment
  protection.
- `server --setup-host` configures forwarding, ublk, and networking as root, so the
  under-test server runs as root on the ephemeral hosted runner. This matches the
  existing sandbox CI. No secret is present in that step.
- Repository administrators can bypass branch protection. No repository code can
  prevent that.

## Firecracker runtime upgrades

Firecracker is never swapped to stock upstream. Required fork APIs (prefault,
snapshot restore, direct drive I/O, and the other features in the runtime contract)
must be ported to `preloopdev/firecracker` first.

Release contract (from the fork's packager):

- Archive `firecracker-<tag>-x86_64.tgz` with root `release-<tag>-x86_64/`, containing
  the binaries `firecracker`, `jailer`, and `cpu-template-helper` (named
  `<name>-<tag>-x86_64`), `LICENSE`, `NOTICE`, `THIRD-PARTY`, the API spec, the
  seccomp filter, and `preloop-runtime-contract.json`.
- `provenance-x86_64.json` (per-arch) and `provenance.json` (index with `complete`,
  `missing_architectures`, `build_origin`, `source_commit`, and `assets.x86_64`).
- `SHA256SUMS` covering the x86_64 and aarch64 archives, their per-arch provenance, and the index.
- `release-pins.json`, a release asset uploaded by the index job with `gh release upload` after the prerelease is created. It is not attested and does not list itself. It contains `schema_version`, `runtime_version`, `tag`, `tag_commit`, `release_id`, `prerelease`, `generated_in_actions` (true for CI builds, false for local builds), and `assets`, where each entry has `name`, `asset_id`, `bytes`, and `sha256`.
- `validation-evidence.json`, one file per release, attached after validation and required for the merge gate. Its top-level keys are `schema_version`, `runtime_version`, `tag_commit`, `release_id`, `architectures` (must include `x86_64`), `archives` (one `{architecture, archive, asset_id, sha256}` entry per listed architecture, matched against the index and the live asset), `suites` (each `{name, result}`, where `result` must be `pass`), `index_sha256` (SHA-256 of the attached `provenance.json`), and `pins_sha256` (SHA-256 of the attached `release-pins.json`). `validator` and `validated_at` are informational. Any other key is refused.
- `resources/preloop-runtime.json` at the source commit, whose SHA-256 is recorded as
  `contract_sha256`. The archive's copy of that file must have the same digest. Its
  `runtime_version` must equal the tag, and `architectures.x86_64.target` must be
  `x86_64-unknown-linux-musl`.

### Two tiers

Validation (lifecycle job, candidate PR):

- A prerelease is accepted only with a matching `release-pins.json`.
- A `github-actions` origin must pass `gh attestation verify` for the x86_64 archive, its provenance file, `provenance.json`, and `SHA256SUMS`, with `--signer-workflow preloopdev/firecracker/.github/workflows/preloop-runtime-release.yml` and `--source-digest` equal to the source commit. The aarch64 files are attested by the same workflow; this gate does not download them.
- A `local-build-record` origin is accepted only for a prerelease whose pins say
  `generated_in_actions: false`. Local builds have no attestations.
- The index may be `complete: false` only when `missing_architectures` names every architecture it omits, and `x86_64` must be present. The index and per-arch provenance must agree. Every binary in `binary_sha256` must be present exactly once with a matching digest, and no other ELF executable may be present. Links, special files, and members outside the release root are refused. The archive's `preloop-runtime-contract.json` must match `contract_sha256`.
- If the manifest pins `[firecracker.kvm].sha256.x86_64` or `executable_sha256.x86_64`, each must equal the verified value.

Production (merge gate):

- The release must be published (not a prerelease) and built by `github-actions`. Its index must be complete with both `x86_64` and `aarch64` entries, each authenticated by `SHA256SUMS`, and both archives and provenance files must be attached.
- `release-pins.json` must be attached and match, and `validation-evidence.json` must be attached and satisfy the rules above.
- aarch64 is build-only and unvalidated. Provisioning and the coexistence harness are
  x86_64 only, and no CI job checks the aarch64 manifest pins. The production index must
  list an aarch64 archive, but its evidence need not cover aarch64. Before a prerelease
  is promoted to stable, an aarch64 lifecycle run must pass on an aarch64 host.

### Procedure

1. The fork builds in CI and publishes a prerelease. The index job attaches `release-pins.json`.
2. A candidate PR points `config/deps_manifest.toml` at that release. Set `[firecracker.kvm]` to `version = "<tag>"` and `url = "https://github.com/preloopdev/firecracker/releases/download/{version}/firecracker-{version}-{arch}.tgz"`, add `sha256 = { x86_64 = "<archive sha256>" }` from `SHA256SUMS`, and add `executable_sha256 = { x86_64 = "<firecracker binary sha256>" }` from `binary_sha256.firecracker`. The lifecycle job validates both x86_64 pins against the verified artifacts. Keep the aarch64 keys from the same release (`sha256.aarch64` and `executable_sha256.aarch64`); no CI job checks them, as described under the production tier.
3. After validation passes, attach `validation-evidence.json`, publish the release
   (prerelease `false`), and record the tracker record's `integration` as `integrated`.
4. Mark the PR ready, require both checks, and merge only after the safety job passes
   on the exact head.

Until the release is published with evidence, the merge gate fails by design.

## AgentENV releases

- `create-pr` (integrated): review the merged content, then merge once both checks
  pass.
- `merge-conflicts` (report): merge the pinned commit into the report branch, resolve
  each conflicted path, and set the record's `integration` to `integrated`. Do not
  change the record's identity. The gate then checks the ancestry and protected paths.
- `requires-manual-review` (report): the report PR carries only the record and
  integrates nothing. Review the listed protected paths and conflicts. Integrate by a
  separate, reviewed change from the target base. Then merge or close the report. The
  tracker will not open another PR for this release. Report PRs also run the lifecycle
  checks, so they become mergeable only once the base pins a validated fork runtime.
- `already-integrated`: nothing to do; no PR is opened.

## Branch protection

Require these checks on `main` (and on any branch that changes a runtime pin):

- `Upstream release safety`
- `Firecracker runtime coexistence`

Dismiss approvals when a PR gains a new commit. Do not allow bypass for routine
operators.

## Current state (2026-10-29 dry-run)

- AgentENV `v0.2.4` is `create-report-pr` / `requires-manual-review`. It changes
  protected paths, and it conflicts with `main` in 25 files. The report's record
  lists both sets, and no upstream code is pushed.
- `kvcache-ai/firecracker` `aenv-deps` is `deployed-baseline`.
- `v1.15.1-patch-v2` is excluded: its tag names a nested-KVM line (`95c9c965`), which is
  not the patch line. The patch line is the pinned identity `patch-v2` (`9fbc98e4`). No
  kvcache release targets that commit, so its record carries the commit alone.
  `v1.16.2` and `v1.17.0` are provenance-only report PRs awaiting porting. To suppress
  `v1.16.2`, raise `published_since` for `firecracker-official`.
