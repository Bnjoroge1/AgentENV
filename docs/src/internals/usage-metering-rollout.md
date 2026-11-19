# Rolling out usage metering

Operator runbook for enabling `GET /sandboxes/{id}/usage` and the usage meter on
a node. The meter is safe to run alone: it only reads `/proc` and answers an
API. The balloon controller is the part that changes VM behaviour, and it ships
**off**.

## 1. Before the upgrade: audit the config

An older experiment left `[memory_autoscaling] enabled = true` in some node
configs. The previous binary ignored it; this one does not.

```toml
[memory_autoscaling]
enabled = false          # or keep true with mode = "observe"
mode = "observe"          # recommended first rollout
stats_interval_s = 5
```

- `enabled = false` ⇒ the controller runs in `observe` and never PATCHes the
  balloon. Free page reporting still runs (it is a pre-boot device setting).
- `enabled = true, mode = "observe"` ⇒ same behaviour, but the policy starts as
  `Auto` so the computed target is the Auto target.
- `enabled = true, mode = "enforce"` ⇒ the balloon actually moves. Do not start
  here on a fleet that has not run observe first.

`stats_interval_s` is applied at boot even when the controller is disabled,
because Firecracker cannot enable statistics later. VMs restored from a golden
baked with `0` never have statistics: the controller degrades to `Manual`-only
and logs once. To give a golden a statistics queue, rebake it with this config
present; no rebake is needed just to *run* the meter.

## 2. Build and install

```bash
cargo build --locked --release -p agentenv -p aenv
install -m 0755 target/release/server /usr/local/bin/server
install -m 0755 target/release/aenv   /usr/local/bin/aenv
systemctl restart aenv.service
```

A restart pauses running sandboxes and resumes them on demand; check
`aenv ls --output json` for nothing stuck in `pausing`/`resuming` afterwards.

## 3. Verify the meter

```bash
ID=$(aenv start -d --timeout 120 <known-good-snapshot>)
aenv usage "$ID"                 # table: CPU, resident/private, sampling health
aenv usage "$ID" --output json   # the exact contract the billing path reads
aenv delete "$ID"
```

What to check:

- `sampling.intervalMs` is the configured interval and `samples` grows.
- `$AENV_HOME_PATH/usage-generation.db` exists and is writable: it is the
  durable high-water mark that keeps a restarted meter's `meterGeneration`
  above anything the billing consumer stored. A node that cannot write it, or
  that lost it together with a paused record's counters, refuses to start the
  meter (those sandboxes report no reading / `unmetered`) rather than risk the
  consumer dropping every new reading as stale. That is fail-closed, not
  fail-silent: billing must settle a missing reading conservatively (full
  allocation or estimate-high), and the consumer must treat any
  `meterGeneration` change as a discontinuity. Do not delete this directory
  while paused sandboxes exist.
- `cpu.usageUsec` rises with guest work and not while paused (`runningMs` also
  stops).
- `memory.residentByteSeconds` and `privateByteSeconds` both increase; private
  is below resident for a restored clone (shared image pages).
- Pausing then reading returns **409** (the meter is attached to the live VMM);
  read before pausing. Resume keeps the same `meterGeneration`, so counters
  continue rather than restart.
- An unknown id returns 404; no API key returns 401.

## 4. Cross-check against the kernel

While a sandbox runs, compare `aenv usage` with the VMM process directly:

```bash
PID=$(pgrep -f "firecracker --api-sock.*$(aenv ls --output json | jq -r '.[0].sandboxID')")
awk '/^(VmRSS|RssAnon|RssFile|RssShmem|VmSwap)/' /proc/$PID/status
awk '{print "utime="$14" stime="$15" guest="$43}' /proc/$PID/stat
```

`usageUsec` should equal `(utime+stime)/CLK_TCK` plus whatever the meter
carried across a pause; the memory gauges should match the `/proc` lines at the
read. A gap larger than one sampling interval means the reader and the meter
did not observe the same instant — re-read before suspecting the meter.

## 5. Rollback

- Stop the controller without a restart: set
  `[memory_autoscaling] enabled = false` and restart, or set policy to
  `Manual` per sandbox (the guest's `deflate_on_oom` stays armed either way).
- Disable the meter only: `[usage_metering] enabled = false`. The API then
  returns 409 for running sandboxes with no meter; it never fabricates zeros.
- Reverting the binary loses the usage endpoint; nothing else depends on it.

## 5b. Isolated-instance notes (learned the hard way)

A second node on a host that already runs a production engine is possible only
with the caveats below; prefer a dedicated host.

- The transient unit must carry **`LimitMEMLOCK=infinity`**: without it the
  isolated ublk daemon fails every device with
  `register buffers: Cannot allocate memory (os error 12)` and the create hangs
  until its 360 s timeout.
- Use **`KillMode=process`** and a stop timeout (prod's unit does), or systemd
  kills the Firecracker children before the server can persist them.
- Disjoint network pools are not enough to make the two nodes independent: the
  allocator reserves the other node's `veth-<slot>` interfaces (so slots do not
  collide), and the firewall helper only touches its own chain.
- Restarting this transient setup did **not** restore the paused sandbox in
  testing (the create journal was retired and no paused record was loaded).
  Treat cross-restart persistence as unverified; it is the subject of the
  persistence work, not of metering.

## 6. What is not covered by this runbook

- Real-VM validation on a host shared with a production engine: a second node
  collides on hard-coded `veth-<slot>` names. Use a dedicated host until the
  network naming is configurable.
- Golden rebake with statistics (needs ≥120 GB free on the bake host).
