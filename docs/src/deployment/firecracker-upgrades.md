# Upgrading Firecracker Runtimes

Firecracker snapshots and paused sandboxes are tied to the exact Firecracker
build that created their VM state. Snapshot format majors are not compatible
across releases, and a different build can change persisted device state even
when its self-reported version is similar.

AgentENV therefore records an immutable runtime identity (build key plus
executable SHA-256) in every capture and in every paused sandbox. Restoring
state selects the recorded build, verifies the executable bytes, and fails
before VM load when that build is absent or changed. AgentENV never converts
VM state to another format and never guesses a runtime from a version string.

## Configure coexisting runtimes

Keep both builds installed side by side and register every non-default build
under `[firecracker.runtimes]`:

```toml
[firecracker]
# Default for new cold starts and for captures that do not pin another build.
binary_path = "/srv/aenv/firecracker/v1.17.0-preloop.1/firecracker"
runtime_id = "v1.17.0-preloop.1"

[firecracker.runtimes."v1.17.0-preloop.1"]
binary_path = "/srv/aenv/firecracker/v1.17.0-preloop.1/firecracker"
sha256 = "<lowercase sha256 of the executable>"

# Retained for snapshots and paused sandboxes created before the upgrade.
[firecracker.runtimes."1.15.1-patch-v1"]
binary_path = "/srv/aenv/firecracker/1.15.1-patch-v1/firecracker"
sha256 = "<lowercase sha256 of the executable>"
```

The value of `sha256` covers the executable bytes, not the release archive.
`binary_path` may point anywhere the service account can read, but paths in
snapshot metadata are never used: only an administrator-configured registry
entry can select an executable.

Captures written before runtime identities existed have no build key. Set
`firecracker.legacy_runtime_id` to the verified original build and register
that build with its executable hash. Without it, those captures fail closed
with an actionable error instead of silently loading in a newer Firecracker.

## Upgrade sequence

1. Install the new build in its own versioned directory and verify its
   executable digest against the release checksum.
2. Add both the new and old registry entries, then restart each node so the
   configuration and warm pool are rebuilt.
3. Change the default `binary_path` / `runtime_id` only after every node can
   resolve the old entry. Old paused sandboxes and published captures continue
   to use the old build; new sandboxes use the new default.
4. Exercise a real lifecycle smoke: create, snapshot, launch from snapshot,
   pause, restart the service, resume, fork, and roll back the default. Confirm
   the recorded executable hash in `/proc/<pid>/exe` matches the selected
   build.
5. Let workloads on the old runtime drain normally. Pausing them keeps them on
   the old build; resuming uses the same build. Do not remove an old entry while
   any paused sandbox, published snapshot, or warm pool entry still references
   it.
6. Remove the old directory and registry entry only after the last reference is
   deleted and verified.

## Rollback

Switch the default `binary_path` / `runtime_id` back and restart the service.
Captures created by the new build remain pinned to the new entry, so rollback
does not make them load in the old build. Keep both entries until the rollback
window closes.

## Fleet rules

- Every node that may resume a given capture must have its recorded runtime
  installed and registered. Otherwise the node rejects the resume before
  loading VM state.
- Do not let old and new nodes share snapshots without that registry parity.
  A mixed fleet is safe only when every node can resolve both builds.
- The warm pool only serves processes whose build key and executable digest
  match the capture/default. A non-matching runtime bypasses the pool and spawns
  the pinned executable directly; it never falls back to a compatible-looking
  version.
- Node-local snapshot caches and temporary work directories are not runtime
  provenance. The registry entry and the executable digest are authoritative.
