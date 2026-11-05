# Publishing golden evidence

Every golden should arrive with the evidence a user needs to judge it: what
packages it contains, which vulnerabilities are known, whether it carries
secrets, and how it did against the pre-flight gate. This page describes how a
bake hands that evidence to the control plane, and what happens when the
control plane is unavailable.

## What is published

Two producers write evidence for the same image digest, and they can run in
either order because ingestion is keyed by digest and is idempotent:

| Producer | Evidence |
|---|---|
| Image build (`gh-runner-images`) | `scan-meta.json`, `trivy-vuln.json`, `sbom.cdx.json`, `secrets.json` |
| Golden bake (this repository) | the 25-item pre-flight JSON and the deployment record (alias, snapshot id, kernel, Firecracker) |

The scan evidence is gated before the image is pushed: a secret finding, or a
fixable OS `HIGH`/`CRITICAL` vulnerability, fails the build. The bake's
pre-flight result is gated before the alias is published: an unwaived `FAIL`
deletes the freshly captured candidate.

## When a bake publishes

The bake runs the pre-flight gate immediately after capture. Once the gate
passes and the alias is published, the bake invokes the evidence hook:

```text
scripts/bake-cpane/publish-image-evidence.sh \
  --digest ghcr.io/preloopdev/gh-runner-images@sha256:... \
  --provenance <bake-provenance.json> \
  --preflight  <preflight.json> \
  --alias      preloop-x86-github24-parity-618-20261103 \
  --snapshot-id <snapshot id> \
  --kernel 6.18.0-preloop3 \
  --firecracker 1.16.1-preloop1
```

`publish-image-evidence.sh` is an adapter: it turns those arguments into the
control plane's ingest contract, which takes an evidence directory, an optional
preflight file and a deployment record. Either side can change its argument
shape without the other noticing.

Environment for the hook:

| Variable | Meaning |
|---|---|
| `PRELOOP_INGEST_SCRIPT` | path to the control plane's `scripts/image-evidence/ingest.sh` |
| `IMAGE_EVIDENCE_DIR` | directory holding the scan evidence for this digest |
| `PRELOOP_API_URL` | control-plane base URL |
| `PRELOOP_API_TOKEN` | publisher credential (never printed or logged) |

## Failure is never a bake failure

A golden that passed its gate is a good golden even if the control plane is
unreachable. So:

- missing credentials skip publication with a warning;
- a failed upload leaves the evidence on disk and appends a retry record
  (`~/aenv-bake/evidence-retry.jsonl`) with the digest and the exact arguments;
- `PRELOOP_IMAGE_EVIDENCE_STRICT=1` turns a failure into a non-zero exit for
  operators who want publication to be mandatory.

Re-running the same command is safe: identical bytes for the same digest and
kind are a no-op, and a re-ingest replaces only the scan rows it owns.

## Tenancy and visibility

- A Preloop-published image is written with no tenant and is readable by every
  tenant.
- A tenant image is written with that tenant and is readable only by it.
- A digest that already belongs to a tenant cannot be overwritten by another,
  and an SBOM is immutable per digest.
- The evidence API requires the PostgreSQL control store; on a SQLite engine
  every image-evidence route returns `501` rather than pretending to work.

## Backfilling an existing image

Images baked before this existed carry no evidence. Scan them with the image
repository's `scripts/scan-image.sh <image@digest> --evidence-dir <dir>`, then
run `publish-image-evidence.sh` with the same digest. The deployment record can
be omitted for an image that is no longer deployed.

## Verifying by hand

Ask the API as a dashboard would: list the images, read the detail, compare the
SBOM you uploaded with the one served, filter packages and vulnerabilities, and
read the pre-flight items. If those agree, the dashboard has what it needs.
