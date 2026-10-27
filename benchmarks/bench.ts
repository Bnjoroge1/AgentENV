// AgentENV bench driver — computesdk/benchmarks semantics, aenv CLI for exec.
//   bun bench.ts tti <cold|snap|snap-thin> <iters>
//   bun bench.ts dax <rootfs|thin> <iters>
//   bun bench.ts snapfork <overlaybd|thin> <iters>
import { execSync } from 'child_process';
import fs from 'fs';

const KEY = process.env.E2B_API_KEY!;
const BASE = 'http://127.0.0.1:8000';
const TPL = 'bench-node';
const H = { 'X-API-Key': KEY, 'Content-Type': 'application/json' };
const [, , cmd, variant = 'cold', iterS = '5'] = process.argv;
const ITERS = parseInt(iterS);

const api = async (m: string, p: string, body?: any) => {
  const r = await fetch(`${BASE}${p}`, { method: m, headers: H, body: body ? JSON.stringify(body) : undefined });
  const t = await r.text();
  try { return { status: r.status, body: t ? JSON.parse(t) : null }; } catch { return { status: r.status, body: { raw: t.slice(0,300) } }; }
};
const create = async (extra: any = {}) => {
  const { status, body } = await api('POST', '/sandboxes', { templateID: TPL, timeout: 900, autoPause: false, ...extra });
  if (status !== 201) throw new Error(`create ${status} ${JSON.stringify(body).slice(0, 300)}`);
  return body.sandboxID as string;
};
const kill = (id: string) => { try { execSync(`aenv rm ${id}`, { stdio: 'pipe' }); } catch {} };
const run = (id: string, c: string) => { try { return execSync(`aenv exec ${id} -- sh -c ${JSON.stringify(c)}`, { stdio: 'pipe' }).toString(); } catch (e: any) { return `EXIT${e.status}: ` + e.stdout?.toString(); } };
const snap = async (id: string, name: string) => { const t = performance.now(); const r = await api('POST', `/sandboxes/${id}/snapshots`, { name }); return { ms: performance.now() - t, id: r.body?.snapshotID ?? r.body?.id, body: r.body }; };
const fork = async (id: string) => { const t = performance.now(); const r = await api('POST', `/sandboxes/${id}/fork`, {}); return { ms: performance.now() - t, id: r.body?.sandboxID, body: r.body }; };
const thin = (n: string, mode = 'snap') => { execSync(`sudo -n /usr/local/sbin/aenv-thindisk ${mode} ${n}`, { stdio: 'pipe' }); return `/dev/mapper/aenv-${n}`; };
const thinRm = (n: string) => { try { execSync(`sudo -n /usr/local/sbin/aenv-thindisk rm ${n}`, { stdio: 'pipe' }); } catch {} };
const stats = (a: number[]) => { const s = [...a].sort((x, y) => x - y); const q = (p: number) => s[Math.min(s.length - 1, Math.ceil(p * s.length) - 1)]; return { n: a.length, med: +q(.5).toFixed(0), p95: +q(.95).toFixed(0), max: +s[s.length - 1].toFixed(0), all: a.map(x => +x.toFixed(0)) }; };

// TTI: create → first successful `node -v` (mirror computesdk tti.bench.ts).
async function tti() {
  let donorSnap: string | undefined;
  let donor: string | undefined;
  const rows: any[] = [];
  try {
  if (variant !== 'cold') {
    donor = await create();
    run(donor, 'echo ok > /seed.txt');
    const s = await snap(donor, `bench-snap-${variant}-${Date.now()}`); donorSnap = s.id;
    console.log('donorSnap', donorSnap, `${s.ms.toFixed(0)}ms`);
    kill(donor);
    donor = undefined;
  }
  for (let i = 0; i < ITERS; i++) {
    const tn = variant === 'snap-thin' ? `t${i}` : undefined;
    let path: string | undefined;
    let id: string | undefined;
    // Cleanup runs even when a step throws, and kills the sandbox *before*
    // detaching its drive: a thin device stays busy while any sandbox still
    // holds it, so removing it first would leave both behind (reproduced by
    // injecting a failure after create).
    try {
      path = tn ? thin(tn, 'snap') : undefined;
      const t0 = performance.now();
      id = await create({ ...(donorSnap ? { templateID: donorSnap } : {}), ...(path ? { attachedDrives: [{ driveID: 'work', source: { hostPath: path }, readOnly: false, mountPath: '/mnt/work' }] } : {}) });
      const t1 = performance.now();
      let out = '', ok = false, tries = 0;
      while (performance.now() - t1 < 30000) { tries++; out = run(id, 'node -v'); if (/v\d+\.\d+/.test(out)) { ok = true; break; } }
      const t2 = performance.now();
      const work = path ? run(id, 'df -h /mnt/work | tail -1; touch /mnt/work/p && echo RW_OK') : '';
      rows.push({ i, createMs: +(t1 - t0).toFixed(0), ttiMs: +(t2 - t0).toFixed(0), tries, ok, work });
      console.log(`#${i} create=${(t1 - t0).toFixed(0)}ms tti=${(t2 - t0).toFixed(0)}ms tries=${tries} ok=${ok} ${work.trim().split('\n').pop()}`);
    } finally {
      if (id) kill(id);
      if (tn) thinRm(tn);
    }
  }
  } finally {
    // The donor outlives the per-iteration loop (it supplies donorSnap), so it
    // needs its own guard.
    if (donor) kill(donor);
  }
  const okRows = rows.filter(r => r.ok);
  console.log('SUMMARY', JSON.stringify({ variant, ...stats(okRows.map(r => r.ttiMs)), fail: rows.length - okRows.length }));
}

// DAX: upload + run dax-benchmark.sh, parse BENCH_PHASE.
async function dax() {
  const root = variant === 'thin' ? '/mnt/work/opencode-bench' : '/tmp/opencode-provider-benchmark';
  for (let i = 0; i < ITERS; i++) {
    const tn = variant === 'thin' ? `dx${i}` : undefined;
    const path = tn ? thin(tn, 'fresh') : undefined;
    const id = await create(path ? { attachedDrives: [{ driveID: 'work', source: { hostPath: path }, readOnly: false, mountPath: '/mnt/work' }] } : {});
    const t0 = performance.now();
    try {
      execSync(`aenv upload ${id} /tmp/dax-benchmark.sh /tmp/dax.sh`, { stdio: 'pipe' });
      const out = run(id, `BENCH_ROOT=${root} BENCH_PROVIDER=aenv-${variant} bash /tmp/dax.sh 2>&1 || true`);
      const phases: Record<string, number> = {};
      for (const m of out.matchAll(/BENCH_PHASE\t(\w+)\t(\d+)/g)) phases[m[1]] = +m[2];
      const fail = out.match(/BENCH_FAIL\t(\w+)/)?.[1];
      console.log(`#${i} phases=${JSON.stringify(phases)} fail=${fail ?? 'none'} wallMs=${(performance.now() - t0).toFixed(0)}`);
      console.log('  tail:', out.split('\n').filter(l => l && !l.startsWith('BENCH_')).slice(-8).join(' | '));
    } finally { kill(id); if (tn) thinRm(tn); }
  }
}

// SNAPSHOT/FORK (VM analog of storage snapshot-fork.bench.ts).
async function snapfork() {
  for (let i = 0; i < ITERS; i++) {
    const tn = variant === 'thin' ? `sf${i}` : undefined;
    let donor: string | undefined;
    let lid: string | undefined;
    let forkId: string | undefined;
    let seedPath: string | undefined;
    const t: any = {};
    const t0 = performance.now();
    // Cleanup must run even when a step throws, or a failed iteration leaks its
    // sandbox, its forks and its thin device (observed as leftover dm devices
    // blocking the next run until manual removal).
    try {
      if (variant === 'thin') {
        const p = thin(tn!, 'fresh');
        t.thinProvMs = +(performance.now() - t0).toFixed(0);
        donor = await create({ attachedDrives: [{ driveID: 'work', source: { hostPath: p }, readOnly: false, mountPath: '/mnt/work' }] });
        seedPath = '/mnt/work/seed.bin';
      } else {
        donor = await create();
        seedPath = '/seed.bin';
      }
      t.seedMd5 = run(donor, `dd if=/dev/urandom of=${seedPath} bs=1M count=32 conv=fsync 2>/dev/null && md5sum ${seedPath} | cut -d' ' -f1`).trim().split('\n').pop();
      const s = await snap(donor, `sf-${variant}-${i}-${Date.now()}`);
      t.snapshotCreateMs = +s.ms.toFixed(0); t.snapId = s.id; t.snapBody = s.body;
      // fork-from-snapshot: launch a fresh sandbox from the committed snapshot
      const l0 = performance.now();
      const { status, body } = await api('POST', '/sandboxes', { templateID: s.id, timeout: 900, autoPause: false });
      t.launchFromSnapshotMs = +(performance.now() - l0).toFixed(0); t.launchStatus = status;
      lid = body?.sandboxID;
      t.verify = lid ? run(lid, `cat ${seedPath} >/dev/null 2>&1 && md5sum ${seedPath} | cut -d' ' -f1`).trim() : 'no-sandbox';
      t.verified = t.verify === t.seedMd5;
      // live fork of the donor (memory + rootfs)
      const f = await fork(donor);
      t.forkFromLiveMs = +f.ms.toFixed(0); t.forkId = f.id;
      forkId = f.id;
      if (f.id) t.forkRead = run(f.id, `cat ${seedPath} >/dev/null 2>&1 && md5sum ${seedPath} | cut -d' ' -f1`).trim();
      console.log(`#${i}`, JSON.stringify(t));
    } finally {
      if (donor) kill(donor);
      if (lid) kill(lid);
      if (forkId) kill(forkId);
      if (tn) thinRm(tn);
    }
  }
}

try {
  if (cmd === 'tti') await tti();
  else if (cmd === 'dax') await dax();
  else if (cmd === 'snapfork') await snapfork();
} catch (e) { console.log('FATAL', String(e).slice(0, 600)); }
