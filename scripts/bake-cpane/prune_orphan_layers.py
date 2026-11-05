#!/usr/bin/env python3
"""prune_orphan_layers.py - report/delete managed layers referenced by no record.

    prune_orphan_layers.py --inventory inv.json [--apply]

Dry-run by default. Refuses to run with an unparsable or null-bodied record, an
alias whose record is missing, or while a live bake holds the bake lock.

`--apply` takes the bake lock atomically for the whole inventory+delete window,
so a bake cannot start mid-run and a live bake makes it refuse. The lock is an
exclusive flock on the bake's own lock file (the same lock the bake acquires);
a leftover file from a killed bake is stale and does not block. Run prune
outside a bake window: holding the lock only prevents the race, it does not make
the upload/commit window atomic, so do not start a bake while prune runs.

Layer deletion uses boto3 with the server config, or a test command with
--delete-layer-command.
"""
import argparse
import json
import os
import subprocess
import sys
import time

DEFAULT_LOCKS = (
    os.path.join(os.environ.get("TMPDIR", "/tmp"), "agentenv-github-x86-golden.lock"),
    os.path.expanduser("~/aenv-bake-tmp/agentenv-github-x86-golden.lock"),
)


class LockBusy(Exception):
    """A live bake owns a lock, or the lock state cannot be proven stale."""


def _lock_dir_state(path):
    """Return (busy, lock_dir) for the mkdir fallback lock next to `path`."""
    lock_dir = path + ".d"
    if not os.path.isdir(lock_dir):
        return False, None
    try:
        with open(os.path.join(lock_dir, "pid")) as fh:
            pid = int(fh.read().strip())
    except (OSError, ValueError):
        # An owner-less directory cannot be proven stale.
        return True, lock_dir
    if pid <= 0:
        return True, lock_dir
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False, lock_dir
    except OSError:
        return True, lock_dir
    return True, lock_dir


def _clear_stale_lock_dir(lock_dir):
    pid_path = os.path.join(lock_dir, "pid")
    try:
        with open(pid_path) as fh:
            pid = int(fh.read().strip())
    except (OSError, ValueError):
        return False
    if pid <= 0:
        return False
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        pass
    except OSError:
        return False
    else:
        return False
    try:
        os.unlink(pid_path)
    except FileNotFoundError:
        pass
    except OSError:
        return False
    try:
        os.rmdir(lock_dir)
    except OSError:
        return False
    return True


def _raise_if_busy(path, acquire=False):
    if os.path.isfile(path):
        import fcntl

        try:
            fd = os.open(path, os.O_RDONLY)
        except OSError:
            raise LockBusy(path) from None
        try:
            fcntl.flock(fd, fcntl.LOCK_SH | fcntl.LOCK_NB)
        except BlockingIOError:
            os.close(fd)
            raise LockBusy(path) from None
        os.close(fd)
    busy, lock_dir = _lock_dir_state(path)
    if busy:
        raise LockBusy(path)
    if acquire and lock_dir and not _clear_stale_lock_dir(lock_dir):
        raise LockBusy(path)


def acquire_guard(locks):
    """Take every bake lock exclusively; refuse if a live bake holds one."""
    import fcntl

    handles = []
    for path in locks:
        _raise_if_busy(path, acquire=True)
        os.makedirs(os.path.dirname(os.path.abspath(path)), exist_ok=True)
        fd = os.open(path, os.O_RDWR | os.O_CREAT, 0o600)
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            os.close(fd)
            raise LockBusy(path) from None
        handles.append((path, fd))
    return handles


def refuse(reason, **extra):
    payload = {"status": "refused", "reason": reason}
    payload.update(extra)
    print(json.dumps(payload, indent=2))
    return 2


def collect_digests(value, out):
    if isinstance(value, dict):
        for key, child in value.items():
            if key in ("digest", "manifest_digest") and isinstance(child, str) and child.startswith("sha256:"):
                out.add(child)
            else:
                collect_digests(child, out)
    elif isinstance(value, list):
        for child in value:
            collect_digests(child, out)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--inventory", default="")
    parser.add_argument("--apply", action="store_true")
    parser.add_argument("--lock-file", action="append", default=[])
    parser.add_argument("--config", default="/var/lib/aenv/config/config.toml")
    parser.add_argument("--delete-layer-command", default="")
    parser.add_argument("--sample", type=int, default=10)
    parser.add_argument("--manifest-out", default="")
    args = parser.parse_args()

    locks = args.lock_file or list(DEFAULT_LOCKS)
    held_locks = []
    if args.apply:
        try:
            held_locks = acquire_guard(locks)
        except LockBusy as exc:
            return refuse("bake-in-progress", locks=[str(exc)])
    else:
        for path in locks:
            try:
                _raise_if_busy(path)
            except LockBusy as exc:
                return refuse("bake-in-progress", locks=[str(exc)])
    # `held_locks` keeps the open fds (and therefore the flocks) until exit.
    temp_inventory = None
    if not args.inventory:
        import tempfile
        fd, temp_inventory = tempfile.mkstemp(prefix="aenv-prune-inventory.", suffix=".json")
        os.close(fd)
        os.chmod(temp_inventory, 0o600)
        inventory_tool = os.path.join(os.path.dirname(os.path.abspath(__file__)), "repo_inventory.py")
        try:
            subprocess.run(
                [sys.executable, inventory_tool, "--config", args.config, "--output", temp_inventory],
                check=True,
                timeout=300,
            )
        except subprocess.CalledProcessError as exc:
            print(json.dumps({"status": "refused", "reason": "inventory-failed", "rc": exc.returncode}, indent=2))
            return 2
        args.inventory = temp_inventory
    try:
        with open(args.inventory) as fh:
            inventory = json.load(fh)
    finally:
        if temp_inventory:
            try:
                os.unlink(temp_inventory)
            except OSError:
                pass
    records = inventory.get("records", [])
    missing_records = inventory.get("aliasesMissingRecords") or []
    if missing_records:
        return refuse("aliases-missing-records", aliases=missing_records)
    bad = []
    for record in records:
        if not isinstance(record, dict):
            bad.append("<non-object record>")
            continue
        # A null (or non-object) body silently yields no references and would
        # classify every layer that record owns as an orphan. Fail closed.
        if record.get("parseError") or not isinstance(record.get("body"), dict):
            bad.append(record.get("id"))
    if bad:
        return refuse("unparsable-record", records=bad)
    refs = set()
    record_layers = inventory.get("recordLayers")
    if record_layers is not None:
        if not isinstance(record_layers, dict):
            return refuse("invalid-layer-map")
        unmapped = sorted(
            record.get("id")
            for record in records
            if isinstance(record, dict) and record.get("id") not in record_layers
        )
        if unmapped:
            return refuse("records-without-layer-map", records=unmapped)
        for digests in record_layers.values():
            refs.update(digests)
    else:
        for record in records:
            collect_digests(record["body"], refs)
    layers = inventory.get("layers", [])
    orphans = [layer for layer in layers if layer["digest"] not in refs]
    bytes_freed = sum(int(layer.get("size", 0)) for layer in orphans)
    manifest = {
        "status": "ok",
        "dryRun": not args.apply,
        "bakeLocksHeld": [path for path, _ in held_locks],
        "layerObjects": len(layers),
        "layerBytes": sum(int(layer.get("size", 0)) for layer in layers),
        "orphanCount": len(orphans),
        "orphanBytes": bytes_freed,
        "orphanSample": orphans[: args.sample],
        "aliasesMissingRecords": inventory.get("aliasesMissingRecords", []),
        "deleted": [],
        "failures": [],
        "generatedAt": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
    }
    if args.apply:
        if args.delete_layer_command:
            for layer in orphans:
                out = subprocess.run(
                    [args.delete_layer_command, layer["key"]],
                    capture_output=True,
                    text=True,
                    timeout=300,
                )
                entry = dict(layer)
                entry["result"] = "deleted" if out.returncode == 0 else "failed"
                if out.returncode != 0:
                    entry["error"] = (out.stderr or out.stdout).strip()[:300]
                    manifest["failures"].append(entry)
                manifest["deleted"].append(entry)
        else:
            try:
                import boto3
                import tomllib
                from botocore.config import Config
            except ImportError:
                print(json.dumps({"status": "refused", "reason": "boto3-missing"}, indent=2))
                return 2
            with open(args.config, "rb") as fh:
                oss = tomllib.load(fh)["backend"]["oss"]
            creds = {}
            process = oss.get("credential_process")
            if process:
                import shlex
                data = json.loads(subprocess.check_output(shlex.split(process), text=True))
                creds = {"aws_access_key_id": data.get("AccessKeyId"),
                         "aws_secret_access_key": data.get("SecretAccessKey"),
                         "aws_session_token": data.get("SessionToken")}
            else:
                creds = {"aws_access_key_id": oss.get("access_key_id"),
                         "aws_secret_access_key": oss.get("access_key_secret")}
            client = boto3.client(
                "s3", endpoint_url=oss["endpoint"], region_name=oss.get("region", "auto"),
                config=Config(signature_version="s3v4", s3={"addressing_style": "path"}), **creds
            )
            for layer in orphans:
                try:
                    client.delete_object(Bucket=oss["bucket"], Key=layer["key"])
                    entry = dict(layer)
                    entry["result"] = "deleted"
                except Exception as exc:  # noqa: BLE001
                    entry = dict(layer)
                    entry["result"] = "failed"
                    entry["error"] = str(exc)[:300]
                    manifest["failures"].append(entry)
                manifest["deleted"].append(entry)
        manifest["status"] = "warn" if manifest["failures"] else "ok"
    if args.manifest_out:
        os.makedirs(os.path.dirname(os.path.abspath(args.manifest_out)), exist_ok=True)
        with open(args.manifest_out, "w") as fh:
            json.dump(manifest, fh, indent=2)
            fh.write("\n")
    print(json.dumps(manifest, indent=2))
    return 1 if manifest["failures"] else 0


if __name__ == "__main__":
    sys.exit(main())
