#!/usr/bin/env python3
"""Runs inside the privileged container: stage services, run scenario groups, write RESULTS.md."""
import json
import os
import signal
import sys
import time
import traceback
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

from e2e import scenarios as S  # noqa: E402
from e2e.core import REC, RESULTS, Ctx, log, pct, summarize, write_json  # noqa: E402
from e2e.infra import (FC_VERSION, KERNEL, Registry, cleanup_rules, disk_free_gb)  # noqa: E402
from e2e.report import write_report  # noqa: E402
from e2e.world import (V_FWD, V_LOWNODE_I, V_OFF, V_TCP_S, V_VS_I, V_VS_REQ, V_VS_S, World)  # noqa: E402

ABORT_FREE_GB = float(os.environ.get("E2E_ABORT_FREE_GB", "35"))

# phase: (variant, [groups in order]). A group may appear in several phases; its checks accumulate.
PHASES = [
    (V_OFF, ["baseline"]),
    (V_VS_I, ["s1", "s3", "s4", "s5", "s6", "s2", "s7", "s8"]),
    (V_LOWNODE_I, ["s8"]),
    (V_TCP_S, ["s1", "s2", "s9"]),
    (V_VS_S, ["s2", "s9"]),
    (V_VS_REQ, ["s11"]),
    (V_FWD, ["s10"]),
    (V_OFF, ["s1", "s3"]),
]
REPEATS = {"baseline": 3, "s1": 3, "s2": 3, "s3": 3, "s4": 3, "s5": 3, "s6": 3, "s7": 5, "s8": 5, "s9": 3,
           "s10": 3, "s11": 3}
ALL_GROUPS = list(REPEATS)

SCENARIO_FUNCS = {g: getattr(S, g, None) for g in ALL_GROUPS}


def main():
    wanted = os.environ.get("E2E_GROUPS", "all")
    groups = ALL_GROUPS if wanted in ("", "all") else [g.strip() for g in wanted.split(",")]
    repeat_override = os.environ.get("E2E_REPEAT", "")
    reps = {g: (int(repeat_override) if repeat_override else REPEATS[g]) for g in groups}
    REC.facts.update({
        "run_id": os.environ.get("E2E_RUN_ID"), "commit": os.environ.get("E2E_COMMIT"),
        "firecracker": FC_VERSION, "kernel": KERNEL, "groups": groups, "repeats": reps,
        "started": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
    })
    registry = Registry()
    world = World(registry)

    def bail(signum, _frame):
        log("signal %s: aborting" % signum)
        raise KeyboardInterrupt

    signal.signal(signal.SIGTERM, bail)
    rc = 0
    try:
        registry.start()
        max_iter = max(reps.values())
        for it in range(1, max_iter + 1):
            for variant, phase_groups in PHASES:
                active = [g for g in phase_groups if g in groups and reps[g] >= it]
                if not active:
                    continue
                log("=== iteration %d: phase %s: %s" % (it, variant.name, ",".join(active)))
                try:
                    world.use(variant)
                except Exception as e:
                    log("server start failed for %s: %s" % (variant.name, e))
                    for g in active:
                        c = Ctx(g, it)
                        c.error(e)
                        c.done()
                    continue
                for g in active:
                    if disk_free_gb() < ABORT_FREE_GB:
                        raise RuntimeError("free disk below %s GiB; aborting" % ABORT_FREE_GB)
                    fn = SCENARIO_FUNCS.get(g)
                    ctx = Ctx(g, it)
                    if fn is None:
                        ctx.skip("scenario not implemented in this harness build")
                        ctx.done()
                        continue
                    t0 = time.time()
                    try:
                        fn(ctx, world)
                    except Exception as e:  # a crashed scenario is a FAIL of its iteration, not of the run
                        ctx.error(e)
                    finally:
                        cleanup_rules()
                        try:
                            if world.server and world.server.alive():
                                world.kill_all()
                        except Exception as e:
                            log("post-scenario cleanup error: %s" % e)
                        ctx.done()
                    log("%s#%d finished in %.0fs" % (g, it, time.time() - t0))
                    write_report(REC)
    except KeyboardInterrupt:
        rc = 130
    except Exception:
        log("driver error:\n" + traceback.format_exc())
        rc = 1
    finally:
        cleanup_rules()
        try:
            world.stop_server()
        except Exception as e:
            log("stop_server error: %s" % e)
        registry.stop()
        REC.facts["finished"] = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())
        write_report(REC)
    failed = [k for k, v in REC.cells.items()
              if v["error"] or any(not c["ok"] for c in v["checks"])]
    log("done: %d cells, %d failed" % (len(REC.cells), len(failed)))
    sys.exit(rc or (1 if failed else 0))


if __name__ == "__main__":
    main()
