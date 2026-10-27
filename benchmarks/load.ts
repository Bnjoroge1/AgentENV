// AgentENV load/chaos driver — raw-socket HTTP/1.1 with optional pipelining.
// Mirrors computesdk/benchmarks semantics at N concurrent in-flight ops.
//
//   bun benchmarks/load.ts --concurrency 10000 --duration 60 \
//       --template bench-mock [--shape steady|burst|ramp|soak|sawtooth] \
//       [--seed 42] [--shard k/N] [--pipeline 8] [--drain 30]
//
// Server side needs `--backend mock` (and optionally `--chaos-policy file.json`).
//
// Two scaling axes, both needed past a few thousand rps:
//   --shard k/N   one logical run split across N driver processes
//   --pipeline K  K requests in flight per socket (one socket per worker)
// Without pipelining each worker owns a socket and waits for its response, so
// throughput is capped by round-trip latency × socket count.

import { Socket, connect } from 'node:net';
import { performance } from 'node:perf_hooks';
import { writeFileSync } from 'node:fs';

const args = process.argv.slice(2);
const arg = (k: string, d: string) => {
  const i = args.indexOf(`--${k}`);
  return i >= 0 ? args[i + 1] : d;
};
const CONCURRENCY = parseInt(arg('concurrency', '100'));
const DURATION_S = parseFloat(arg('duration', '60'));
const DRAIN_S = parseFloat(arg('drain', '30'));
const SHAPE = arg('shape', 'steady');
const SEED = parseInt(arg('seed', '42'));
const HOST = arg('host', '127.0.0.1');
const PORT = parseInt(arg('port', '8000'));
const KEY = process.env.E2B_API_KEY ?? 'e2b_mock';
const TEMPLATE = arg('template', 'bench-mock');
const OUT = arg('out', `load-${Date.now()}.json`);
const PIPELINE = Math.max(1, parseInt(arg('pipeline', '1')));
// Loopback source-address pool. Every 127.x.x.x address has its own ephemeral
// port range, so rotating source addresses multiplies the number of client
// sockets one host can hold (~64k ports each). Past ~30k sockets a single
// source address starts failing connects instantly, which shows up as a
// throughput collapse with a ~100% error rate.
const SRC_IP_BASE = arg('src-ip-base', '');
const SRC_IPS: string[] = SRC_IP_BASE
  ? Array.from({ length: parseInt(arg('src-ips', '8')) }, (_, i) => {
      const parts = SRC_IP_BASE.split('.').map(Number);
      return `${parts[0]}.${parts[1]}.${parts[2]}.${parts[3] + i}`;
    })
  : [];
type OpName = 'create' | 'kill' | 'snapshot' | 'fork' | 'pause' | 'resume' | 'list';
const OP_WEIGHTS: Array<readonly [OpName, number]> = [
  ['create', 38],
  ['kill', 36],
  ['snapshot', 10],
  ['fork', 10],
  ['pause', 2],
  ['resume', 2],
  ['list', 2],
];
const requestedOps = arg('ops', '').split(',').filter(Boolean);
const knownOps: Record<string, true> = {
  create: true, kill: true, snapshot: true, fork: true,
  pause: true, resume: true, list: true,
};
for (const op of requestedOps) {
  if (!(op in knownOps)) throw new Error(`unknown --ops value: ${op}`);
}
const enabledOps = OP_WEIGHTS.filter(([op]) =>
  requestedOps.length === 0 || requestedOps.includes(op)
);
if (enabledOps.length === 0) throw new Error('--ops selected no operations');
const enabledWeight = enabledOps.reduce((total, [, weight]) => total + weight, 0);
const chooseOp = (): OpName => {
  let choice = rand() * enabledWeight;
  for (const [op, weight] of enabledOps) {
    choice -= weight;
    if (choice < 0) return op;
  }
  return enabledOps[enabledOps.length - 1][0];
};
// Pre-seed N sandboxes before the timed window so ops that need an existing
// sandbox (kill/snapshot/fork/pause/resume) can be measured in isolation.
const SEED_SANDBOXES = parseInt(arg('seed-sandboxes', '0'));
// Random sampling makes concurrent deletes collide on the same sandbox, and the
// orchestrator serializes duplicate deletes (the second waits for the first).
// `--sample distinct` pops a unique id per op so a probe measures the operation
// itself rather than the idempotency wait.
const SAMPLE_DISTINCT = arg('sample', 'random') === 'distinct';
const [SHARD_K, SHARD_N] = arg('shard', '0/1').split('/').map(Number);
const EFFECTIVE_CONC = Math.max(1, Math.floor(CONCURRENCY / SHARD_N));

// ── seeded RNG (xorshift64*) — same algorithm as the server-side ChaosPolicy ──
// Offsetting by shard keeps shards from issuing an identical op sequence.
let rng = (
  BigInt(SEED)
  + BigInt(SHARD_K + 1) * 0x9E3779B97F4A7C15n
) & 0xFFFFFFFFFFFFFFFFn;
if (rng === 0n) rng = 0x9E3779B97F4A7C15n;
const nextU64 = () => {
  rng ^= rng >> 12n; rng ^= (rng << 25n) & 0xFFFFFFFFFFFFFFFFn; rng ^= rng >> 27n;
  return (rng * 0x2545F4914F6CDD1Dn) & 0xFFFFFFFFFFFFFFFFn;
};
const rand = () => Number(nextU64() % 1_000_000n) / 1_000_000;

const results = { ok: 0, err: 0 };
// All transport failures, including untimed seed/drain work.
let transportErrorsTotal = 0;
// Transport failures from the timed workload only; these are excluded from
// rps and HTTP error-rate calculations.
let timedConnectErrors = 0;
let driverErrors = 0;
const driverErrorSamples: string[] = [];

const recordDriverError = (error: unknown) => {
  driverErrors++;
  const message = error instanceof Error ? error.stack ?? error.message : String(error);
  if (driverErrorSamples.length < 3 && !driverErrorSamples.includes(message)) {
    driverErrorSamples.push(message.slice(0, 300));
  }
};

// ── HTTP/1.1 pipelined connection ─────────────────────────────────────────────
// Responses arrive in request order on a connection, so a FIFO of pending
// resolvers pairs them.
interface Resp { status: number; body: string }

class Conn {
  private socket: Socket;
  /// Unconsumed input lives in `slab[start..end)`.
  private slab = Buffer.allocUnsafe(64 * 1024);
  private start = 0;
  private end = 0;
  private pending: Array<{ resolve: (r: Resp) => void }> = [];
  private closed = false;
  inFlight = 0;

  constructor(localAddress?: string) {
    this.socket = connect(localAddress ? { host: HOST, port: PORT, localAddress } : { host: HOST, port: PORT });
    this.socket.setNoDelay(true);
    this.socket.setKeepAlive(true);
    this.socket.on('data', (chunk) => this.onData(chunk));
    this.socket.on('error', () => this.failAll());
    this.socket.on('close', () => this.failAll());
  }

  /// Appends `chunk`, compacting consumed bytes and growing the slab when
  /// needed. Appending into a reusable slab keeps the read path linear;
  /// `Buffer.concat` per chunk is quadratic per response and measurably capped
  /// throughput on large bodies.
  private append(chunk: Buffer) {
    if (this.start > 0) {
      this.slab.copy(this.slab, 0, this.start, this.end);
      this.end -= this.start;
      this.start = 0;
    }
    if (this.slab.length - this.end < chunk.length) {
      const grown = Buffer.allocUnsafe(
        Math.max(this.slab.length * 2, this.end + chunk.length),
      );
      this.slab.copy(grown, 0, 0, this.end);
      this.slab = grown;
    }
    chunk.copy(this.slab, this.end);
    this.end += chunk.length;
  }

  private onData(chunk: Buffer) {
    this.append(chunk);
    // Drain every complete response currently buffered, in order. Parse using
    // bytes: Content-Length is a byte count, while JavaScript string length is
    // UTF-16 code units and corrupts pipelined frames containing non-ASCII JSON.
    for (;;) {
      const sep = this.slab.indexOf('\r\n\r\n', this.start);
      if (sep < 0 || sep >= this.end) return;
      const head = this.slab.subarray(this.start, sep).toString('ascii');
      const status = parseInt(head.split(' ', 2)[1] ?? '0', 10);
      const m = /content-length:\s*(\d+)/i.exec(head);
      const bodyless = (status >= 100 && status < 200) || status === 204 || status === 304;
      if (!m && !bodyless) {
        this.failAll('unsupported-response-framing');
        return;
      }
      const want = m ? parseInt(m[1], 10) : 0;
      const bodyStart = sep + 4;
      const bodyEnd = bodyStart + want;
      if (this.end < bodyEnd) return;
      const body = this.slab.subarray(bodyStart, bodyEnd).toString('utf8');
      this.start = bodyEnd;
      const next = this.pending.shift();
      this.inFlight--;
      next?.resolve({ status, body });
    }
  }

  private failAll(reason = 'socket-error') {
    if (this.closed) return;
    this.closed = true;
    if (!this.socket.destroyed) this.socket.destroy();
    const pending = this.pending;
    this.pending = [];
    this.inFlight = 0;
    transportErrorsTotal += pending.length;
    for (const p of pending) p.resolve({ status: 0, body: reason });
  }

  get usable() {
    return !this.closed && !this.socket.destroyed;
  }

  close() {
    this.socket.destroy();
  }

  send(method: string, path: string, body?: object): Promise<Resp> {
    if (!this.usable) {
      const { promise, resolve } = Promise.withResolvers<Resp>();
      transportErrorsTotal++;
      resolve({ status: 0, body: 'socket-closed' });
      return promise;
    }
    const payload = body ? JSON.stringify(body) : '';
    const head = `${method} ${path} HTTP/1.1\r\nHost: ${HOST}:${PORT}\r\nX-API-Key: ${KEY}\r\nContent-Type: application/json\r\nContent-Length: ${Buffer.byteLength(payload)}\r\n\r\n`;
    const { promise, resolve } = Promise.withResolvers<Resp>();
    this.pending.push({ resolve });
    this.inFlight++;
    this.socket.write(head + payload);
    return promise;
  }
}

// One connection per worker slot: `--concurrency` bounds in-flight ops and
// `--pipeline` bounds how many of them share a socket. Slots are reused after a
// connection dies (`Connection: close`, server restart), so a long run keeps
// making progress instead of failing every request on a dead socket.
const conns: Conn[] = [];
const conn = (slot: number): Conn => {
  const existing = conns[slot];
  if (existing?.usable) return existing;
  return (conns[slot] = new Conn(
    SRC_IPS.length ? SRC_IPS[slot % SRC_IPS.length] : undefined,
  ));
};

// ── workload ──────────────────────────────────────────────────────────────────
// `live` answers membership; `liveIds` gives O(1) random sampling. Spreading
// the Set per op (`[...live]`) allocated an array the size of the live set on
// every kill/snapshot/fork, which capped the driver long before the server.
const live = new Set<string>();
const liveIds: string[] = [];
const liveIndex = new Map<string, number>();
const addLive = (id: string) => {
  if (live.has(id)) return;
  live.add(id);
  liveIndex.set(id, liveIds.length);
  liveIds.push(id);
};
// Swap-remove keeps sampling O(1): at 100k live sandboxes a linear scan per
// kill would dominate the driver.
const removeLive = (id: string) => {
  if (!live.delete(id)) return;
  const idx = liveIndex.get(id);
  if (idx === undefined) return;
  liveIndex.delete(id);
  const last = liveIds.pop() as string;
  if (idx < liveIds.length) {
    liveIds[idx] = last;
    liveIndex.set(last, idx);
  }
};
const byOp: Record<string, { n: number; ok: number; err: number; ms: number[] }> = {};
const inflight = { n: 0 };
let opsDone = 0;

// First few distinct error bodies per op, so a failing run explains itself
// instead of reporting a bare error rate.
const errorSamples: Record<string, string[]> = {};
const recordError = (op: string, body: string) => {
  const samples = (errorSamples[op] ??= []);
  const trimmed = body.slice(0, 160);
  if (samples.length < 3 && !samples.includes(trimmed)) samples.push(trimmed);
};

const record = (
  op: string,
  ms: number,
  ok: boolean,
  body?: string,
  transportError = false,
) => {
  opsDone++;
  if (transportError) timedConnectErrors++;
  const b = (byOp[op] ??= { n: 0, ok: 0, err: 0, ms: [] });
  b.n++; ok ? (b.ok++, results.ok++) : (b.err++, results.err++);
  if (!ok && body) recordError(op, body);
  if (b.ms.length < 200_000) b.ms.push(ms); // cap histogram memory
};

// Completed HTTP transactions from the timed window. Transport failures never
// count as throughput: at 40k+ sockets a client that runs out of ephemeral
// ports fails instantly and would otherwise report ~500k "rps".
const served = () => results.ok + results.err - timedConnectErrors;

// `distinct` claims the id outright so no concurrent op targets it; the caller
// must return it when the operation fails.
const claimLive = () => {
  if (!liveIds.length) return null;
  const id = liveIds[liveIds.length - 1];
  removeLive(id);
  return id;
};
const sampleLive = () =>
  liveIds.length ? liveIds[Number(nextU64() % BigInt(liveIds.length))] : null;

// Weighted mix shifted toward kill so `live` stays bounded — at C=10k the
// transient live set is what exercises orchestrator bookkeeping, not
// unbounded growth. On failure the sandbox may still exist; we keep the id in
// `live` anyway (correctness over accounting — it gets cleaned in drain).
const runOp = async (c: Conn) => {
  const op = chooseOp();
  const t0 = performance.now();

  switch (op) {
    case 'create': {
      const r = await c.send('POST', '/sandboxes', {
        templateID: TEMPLATE, timeout: 900, autoPause: false,
      });
      const ok = r.status === 201;
      record(op, performance.now() - t0, ok, r.body, r.status === 0);
      if (ok) {
        try { addLive(JSON.parse(r.body).sandboxID); } catch (error) { recordDriverError(error); }
      }
      return;
    }
    case 'kill': {
      const id = SAMPLE_DISTINCT ? claimLive() : sampleLive();
      if (!id) return;
      const r = await c.send('DELETE', `/sandboxes/${id}`);
      const ok = r.status === 204 || r.status === 200 || r.status === 404;
      record(op, performance.now() - t0, ok, r.body, r.status === 0);
      if (ok) removeLive(id);
      else if (SAMPLE_DISTINCT) addLive(id);
      return;
    }
    case 'snapshot': {
      const id = SAMPLE_DISTINCT ? claimLive() : sampleLive();
      if (!id) return;
      const r = await c.send('POST', `/sandboxes/${id}/snapshots`, {
        name: `s-${id.slice(0, 8)}-${nextU64()}`,
      });
      record(op, performance.now() - t0, r.status === 201 || r.status === 200, r.body, r.status === 0);
      if (SAMPLE_DISTINCT) addLive(id);
      return;
    }
    case 'fork': {
      const id = SAMPLE_DISTINCT ? claimLive() : sampleLive();
      if (!id) return;
      const r = await c.send('POST', `/sandboxes/${id}/fork`, {});
      const ok = r.status === 201 || r.status === 200;
      record(op, performance.now() - t0, ok, r.body, r.status === 0);
      if (SAMPLE_DISTINCT) addLive(id);
      if (ok) {
        // Forks return children; tracking them keeps drain honest about what
        // the server actually created.
        try {
          for (const item of JSON.parse(r.body)) {
            const child = item?.sandbox?.sandboxID ?? item?.sandboxID;
            if (child) addLive(child);
          }
        } catch (error) { recordDriverError(error); }
      }
      return;
    }
    case 'pause': {
      const id = sampleLive();
      if (!id) return;
      const r = await c.send('POST', `/sandboxes/${id}/pause`, {});
      record(op, performance.now() - t0, r.status === 200 || r.status === 204, r.body, r.status === 0);
      return;
    }
    case 'resume': {
      const id = sampleLive();
      if (!id) return;
      // The endpoint requires a JSON body; without one the request is a 415.
      const r = await c.send('POST', `/sandboxes/${id}/resume`, { timeout: 900 });
      record(op, performance.now() - t0, r.status === 200 || r.status === 201, r.body, r.status === 0);
      return;
    }
    case 'list': {
      const r = await c.send('GET', '/v2/sandboxes');
      record(op, performance.now() - t0, r.status === 200, r.body, r.status === 0);
    }
  }
};

const shapeTarget = (elapsedS: number): number => {
  switch (SHAPE) {
    case 'ramp': {
      const half = DURATION_S / 2;
      const c = elapsedS < half
        ? 1 + (EFFECTIVE_CONC - 1) * (elapsedS / half)
        : EFFECTIVE_CONC - (EFFECTIVE_CONC - 1) * ((elapsedS - half) / half);
      return Math.max(1, Math.round(c));
    }
    case 'sawtooth': return Math.floor(elapsedS) % 10 < 5 ? EFFECTIVE_CONC : Math.max(1, EFFECTIVE_CONC / 100);
    default: return EFFECTIVE_CONC; // steady | burst | soak
  }
};

const quant = (xs: number[], q: number) => {
  if (!xs.length) return 0;
  const s = [...xs].sort((a, b) => a - b);
  return s[Math.min(s.length - 1, Math.floor(q * s.length))];
};

// ── pre-seed (untimed) ────────────────────────────────────────────────────────
if (SEED_SANDBOXES > 0) {
  // Seed over many connections: one socket makes a 100k-sandbox seed take
  // minutes, which starves the timed window.
  const seedConns = 32;
  const perConn = Math.ceil(SEED_SANDBOXES / seedConns);
  process.stderr.write(`seeding ${SEED_SANDBOXES} sandboxes over ${seedConns} conns…\n`);
  await Promise.all(Array.from({ length: seedConns }, async (_, slot) => {
    for (let i = 0; i < perConn; i += 32) {
      const batch = Math.min(32, perConn - i);
      const c = conn(slot);
      await Promise.all(Array.from({ length: batch }, async () => {
        const r = await c.send('POST', '/sandboxes', { templateID: TEMPLATE, timeout: 3600, autoPause: false });
        if (r.status === 201) {
          try { addLive(JSON.parse(r.body).sandboxID); } catch (error) { recordDriverError(error); }
        }
      }));
    }
  }));
  process.stderr.write(`seeded; live=${live.size}\n`);
}

const t0 = Date.now();
const tEnd = t0 + DURATION_S * 1000;
const slots = Math.max(1, Math.ceil(EFFECTIVE_CONC / PIPELINE));
const workers = Array.from({ length: slots }, async (_, slot) => {
  while (Date.now() < tEnd) {
    const target = shapeTarget((Date.now() - t0) / 1000);
    if (inflight.n >= target) { await new Promise(r => setTimeout(r, 1)); continue; }
    // Pipeline depth per socket, bounded by the global in-flight target.
    const burst = Math.min(PIPELINE, Math.max(1, target - inflight.n));
    inflight.n += burst;
    const c = conn(slot);
    await Promise.all(Array.from({ length: burst }, () =>
      runOp(c).catch(recordDriverError)
    ));
    inflight.n -= burst;
  }
});

const tick = setInterval(() => {
  const el = (Date.now() - t0) / 1000;
  process.stderr.write(`t=${el.toFixed(0)}s inflight=${inflight.n} live=${live.size} ok=${results.ok} err=${results.err} ops=${opsDone}\n`);
}, 2000);

await Promise.all(workers);
clearInterval(tick);

// Drain phase: kill whatever is left live after the timed window so a leaky
// run still reports the leak rather than the harness hiding it.
const drainEnd = Date.now() + DRAIN_S * 1000;
while (live.size > 0 && Date.now() < drainEnd) {
  const batch = liveIds.slice(0, 500);
  const drainConn = conn(slots);
  await Promise.all(batch.map(async (id) => {
    const r = await drainConn.send('DELETE', `/sandboxes/${id}`);
    if (r.status === 204 || r.status === 200 || r.status === 404) removeLive(id);
  }));
}
// `live_at_end` is only a leak if the drain budget was enough to attempt
// every kill; otherwise it is harness truncation, not server-side leakage.
const drainComplete = live.size === 0;
process.stderr.write(`drain ${drainComplete ? 'complete' : 'incomplete (budget exhausted)'}; live=${live.size}\n`);
while (inflight.n > 0) await new Promise(r => setTimeout(r, 20));
for (const c of conns) c.close();

const lats = Object.values(byOp).flatMap(b => b.ms);
const summary = {
  shape: SHAPE, concurrency: EFFECTIVE_CONC, pipeline: PIPELINE, shard: `${SHARD_K}/${SHARD_N}`,
  duration_s: DURATION_S, seed: SEED,
  template: TEMPLATE, total: opsDone, ok: results.ok, err: results.err,
  connect_errors: timedConnectErrors,
  transport_errors_total: transportErrorsTotal,
  driver_errors: driverErrors,
  driver_error_samples: driverErrorSamples,
  rps: +((served()) / DURATION_S).toFixed(1),
  error_rate: +((results.err - timedConnectErrors) / Math.max(1, served())).toFixed(4),
  live_at_end: live.size,
  drain_complete: drainComplete,
  p50: quant(lats, 0.5), p95: quant(lats, 0.95), p99: quant(lats, 0.99), max: lats.length ? Math.max(...lats) : 0,
  error_samples: errorSamples,
  by_op: Object.fromEntries(Object.entries(byOp).map(([k, v]) => [k, {
    n: v.n, ok: v.ok, err: v.err, p50: quant(v.ms, 0.5), p95: quant(v.ms, 0.95), p99: quant(v.ms, 0.99),
  }])),
};
console.log('SUMMARY', JSON.stringify(summary));
writeFileSync(OUT, JSON.stringify(summary, null, 2));

const assertions = {
  no_leaks: drainComplete,
  no_driver_errors: driverErrors === 0,
  throughput_rps: summary.rps,
  error_rate: summary.error_rate,
  connect_errors: timedConnectErrors,
  transport_errors_total: transportErrorsTotal,
};
console.log('INVARIANTS', JSON.stringify(assertions));
process.exit(assertions.no_leaks && assertions.no_driver_errors ? 0 : 1);
