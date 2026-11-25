"""Shared plumbing: logging, subprocess helpers, statistics, result recording."""
import hashlib
import json
import os
import re
import subprocess
import sys
import threading
import time
import traceback
from pathlib import Path

RESULTS = Path(os.environ.get("E2E_RESULTS", "/results"))
RAW = RESULTS / "raw"
RAW.mkdir(parents=True, exist_ok=True)

_log_lock = threading.Lock()
_driver_log = open(RAW / "driver.log", "a", buffering=1)
_ANSI = re.compile(r"\x1b\[[0-9;]*[A-Za-z]")


def log(msg):
    line = "[%s] %s" % (time.strftime("%H:%M:%S"), msg)
    with _log_lock:
        print(line, flush=True)
        _driver_log.write(line + "\n")


def strip_ansi(s):
    return _ANSI.sub("", s)


class Res:
    """Result of a finished subprocess."""

    def __init__(self, rc, out, err, secs, timed_out=False):
        self.rc, self.out, self.err, self.secs, self.timed_out = rc, out, err, secs, timed_out

    @property
    def ok(self):
        return self.rc == 0 and not self.timed_out

    def brief(self, n=300):
        return "rc=%s%s %.2fs out=%r err=%r" % (
            self.rc, " TIMEOUT" if self.timed_out else "", self.secs,
            self.out[-n:], self.err[-n:])


def sh(cmd, timeout=60, env=None, input=None, cwd=None):
    """Run a command (list or shell string), always bounded by `timeout`."""
    t0 = time.monotonic()
    p = subprocess.Popen(
        cmd, shell=isinstance(cmd, str), stdin=subprocess.PIPE if input is not None else subprocess.DEVNULL,
        stdout=subprocess.PIPE, stderr=subprocess.PIPE, env=env, cwd=cwd, start_new_session=True)
    try:
        out, err = p.communicate(input=input, timeout=timeout)
        timed_out = False
    except subprocess.TimeoutExpired:
        try:
            os.killpg(p.pid, 9)
        except ProcessLookupError:
            pass
        out, err = p.communicate()
        timed_out = True
    return Res(p.returncode, out.decode(errors="replace"), err.decode(errors="replace"),
               time.monotonic() - t0, timed_out)


def stream_hash(cmd, timeout, env=None):
    """Run `cmd`, hashing its stdout incrementally. Returns (rc, nbytes, sha256hex, secs, stderr)."""
    t0 = time.monotonic()
    p = subprocess.Popen(cmd, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                         stderr=subprocess.PIPE, env=env, start_new_session=True)
    h = hashlib.sha256()
    n = 0
    err_chunks = []

    def drain_err():
        err_chunks.append(p.stderr.read())

    te = threading.Thread(target=drain_err, daemon=True)
    te.start()
    timer = threading.Timer(timeout, lambda: os.killpg(p.pid, 9))
    timer.start()
    try:
        while True:
            chunk = p.stdout.read(1 << 20)
            if not chunk:
                break
            h.update(chunk)
            n += len(chunk)
        rc = p.wait()
    finally:
        timer.cancel()
    te.join(5)
    return rc, n, h.hexdigest(), time.monotonic() - t0, b"".join(err_chunks).decode(errors="replace")


def sha256_file(path, bufsize=1 << 22):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        while True:
            b = f.read(bufsize)
            if not b:
                break
            h.update(b)
    return h.hexdigest()


def pct(values, p):
    if not values:
        return float("nan")
    s = sorted(values)
    k = (len(s) - 1) * p / 100.0
    lo = int(k)
    hi = min(lo + 1, len(s) - 1)
    return s[lo] + (s[hi] - s[lo]) * (k - lo)


def summarize(values):
    if not values:
        return {"n": 0}
    return {"n": len(values), "min": min(values), "p50": pct(values, 50), "p90": pct(values, 90),
            "p99": pct(values, 99), "max": max(values), "mean": sum(values) / len(values)}


class Recorder:
    """Collects per-(group, iteration) checks plus free-form perf data."""

    def __init__(self):
        self.lock = threading.Lock()
        self.cells = {}   # (group, iteration) -> dict
        self.perf = {}    # name -> {arm -> [values]}
        self.facts = {}   # misc key -> value (versions, commits, ...)
        self.defects = []

    def cell(self, group, it):
        with self.lock:
            return self.cells.setdefault((group, it), {
                "checks": [], "expected_failures": [], "notes": [], "evidence": [], "error": None, "started": time.time(),
                "ended": None, "skipped": None})

    def add_perf(self, name, arm, values):
        with self.lock:
            self.perf.setdefault(name, {}).setdefault(arm, []).extend(values)

    def to_json(self):
        with self.lock:
            return {
                "facts": self.facts,
                "defects": self.defects,
                "cells": {"%s#%s" % k: v for k, v in self.cells.items()},
                "perf": self.perf,
            }


REC = Recorder()


class Ctx:
    """Handle passed to scenario code for one (group, iteration)."""

    def __init__(self, group, it):
        self.group, self.it = group, it
        self.cell = REC.cell(group, it)
        self.logf = open(RAW / ("%s-iter%d.log" % (group, it)), "a", buffering=1)

    def log(self, msg):
        line = "[%s] %s" % (time.strftime("%H:%M:%S"), msg)
        self.logf.write(line + "\n")
        log("%s#%d %s" % (self.group, self.it, msg))

    def check(self, name, ok, detail=""):
        ok = bool(ok)
        self.cell["checks"].append({"name": name, "ok": ok, "detail": str(detail)[:2000]})
        self.log("%s %s%s" % ("PASS" if ok else "FAIL", name, (" -- " + str(detail)[:500]) if detail else ""))
        return ok
    def expected_failure(self, name, detail=""):
        item = {"name": name, "detail": str(detail)[:2000]}
        self.cell["expected_failures"].append(item)
        self.log("EXPECTED FAIL %s%s" % (name, (" -- " + str(detail)[:500]) if detail else ""))
    def note(self, text):
        self.cell["notes"].append(str(text))
        self.log("NOTE " + str(text))

    def evidence(self, label, text):
        self.cell["evidence"].append({"label": label, "text": str(text)[:6000]})
        self.logf.write("--- evidence: %s\n%s\n" % (label, text))

    def skip(self, reason):
        self.cell["skipped"] = reason
        self.log("NOT RUN: " + reason)

    def error(self, exc):
        self.cell["error"] = "".join(traceback.format_exception(type(exc), exc, exc.__traceback__))[-4000:]
        self.log("ERROR " + self.cell["error"])

    def perf(self, name, arm, values):
        REC.add_perf(name, arm, values if isinstance(values, list) else [values])

    def done(self):
        self.cell["ended"] = time.time()
        self.logf.close()


class Defect:
    pass


def now():
    return time.monotonic()


def wait_until(pred, timeout, interval=0.25, what=""):
    end = time.monotonic() + timeout
    last = None
    while time.monotonic() < end:
        try:
            last = pred()
            if last:
                return last
        except Exception as e:  # predicate may race with state changes
            last = e
        time.sleep(interval)
    return False


def write_json(path, obj):
    Path(path).write_text(json.dumps(obj, indent=1, default=str))
