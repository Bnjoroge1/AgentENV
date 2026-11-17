#!/usr/bin/env python3
"""Fill a local OCI layout with layers an image copy could not complete.

GHCR serves blobs from a CDN that truncates multi-GB transfers on this link, and
regctl restarts a whole blob when that happens, so a 2.5 GB layer may never
finish. The CDN honours byte ranges, so this fetches missing layers in chunks,
retries every failure (truncated reads included), refreshes the signed URL when
it expires, and verifies each assembled file against the manifest digest.

Progress is recorded in `<blob>.done`, so a restart resumes instead of starting
over. Complete blobs are left untouched.

Usage:
  fetch-layers.py --layout DIR --image sha256:... [--chunk-mib 16] [--jobs 24]
"""
from __future__ import annotations

import argparse
import base64
import hashlib
import http.client
import json
import os
import sys
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
from concurrent.futures import ThreadPoolExecutor, as_completed
from pathlib import Path

REPO = os.environ.get("AENV_IMAGE_REPO", "preloopdev/gh-runner-images")
DONE_MARKER = "ALL LAYERS COMPLETE"


def credentials() -> tuple[str, str]:
    config = json.load(open(os.path.expanduser("~/.docker/config.json")))
    for host, entry in config.get("auths", {}).items():
        if "ghcr.io" in host and "auth" in entry:
            user, _, password = base64.b64decode(entry["auth"]).decode().partition(":")
            return user, password
    raise SystemExit("no ghcr.io credential in ~/.docker/config.json")


def pull_token(user: str, password: str) -> str:
    url = ("https://ghcr.io/token?service=ghcr.io&scope="
           + urllib.parse.quote(f"repository:{REPO}:pull"))
    request = urllib.request.Request(url, headers={
        "Authorization": "Basic " + base64.b64encode(f"{user}:{password}".encode()).decode()})
    with urllib.request.urlopen(request, timeout=30) as response:
        return json.load(response)["token"]


def manifest_layers(token: str, image: str) -> list[dict]:
    request = urllib.request.Request(
        f"https://ghcr.io/v2/{REPO}/manifests/{image}",
        headers={"Authorization": f"Bearer {token}",
                 "Accept": "application/vnd.oci.image.manifest.v1+json"})
    with urllib.request.urlopen(request, timeout=60) as response:
        return json.load(response)["layers"]


def blob_location(token: str, digest: str) -> str:
    request = urllib.request.Request(
        f"https://ghcr.io/v2/{REPO}/blobs/{digest}",
        headers={"Authorization": f"Bearer {token}"})

    class NoRedirect(urllib.request.HTTPRedirectHandler):
        def redirect_request(self, *args, **kwargs):
            return None

    try:
        urllib.request.build_opener(NoRedirect).open(request, timeout=60)
    except urllib.error.HTTPError as err:
        location = err.headers.get("Location")
        if location:
            return location
        raise RuntimeError(f"no redirect for {digest}: HTTP {err.code}") from err
    raise RuntimeError(f"blob {digest} answered without a redirect")


class Cdn:
    """Signed CDN URL for one blob. GHCR's redirect carries an expiry of about an
    hour, so a long fetch re-mints it instead of reusing a dead URL."""

    def __init__(self, token: str, digest: str) -> None:
        self.token = token
        self.digest = digest
        self.lock = threading.Lock()
        self.url = blob_location(token, digest)

    def get(self) -> str:
        with self.lock:
            return self.url

    def refresh(self) -> None:
        with self.lock:
            self.url = blob_location(self.token, self.digest)


def fetch_chunk(cdn: Cdn, start: int, end: int, handle, budget: int = 12) -> None:
    want = end - start + 1
    last: Exception | None = None
    for attempt in range(budget):
        try:
            request = urllib.request.Request(cdn.get(), headers={"Range": f"bytes={start}-{end}"})
            with urllib.request.urlopen(request, timeout=180) as response:
                if response.status != 206:
                    raise RuntimeError(f"HTTP {response.status}")
                data = response.read()
            if len(data) != want:
                raise RuntimeError(f"short read {len(data)}/{want}")
            handle.seek(start)
            handle.write(data)
            return
        except urllib.error.HTTPError as err:
            last = err
            if err.code in (401, 403):
                try:
                    cdn.refresh()
                except Exception:  # noqa: BLE001 - retried by the next attempt
                    pass
        except Exception as err:  # noqa: BLE001 - truncated reads, resets, timeouts
            last = err
        time.sleep(min(30, 2 ** attempt))
    raise RuntimeError(f"chunk {start}-{end} failed after {budget} attempts: {last}")


def file_digest(path: Path) -> str:
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for block in iter(lambda: handle.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def fetch_layer(cdn: Cdn, digest: str, size: int, target: Path, chunk: int, jobs: int, rounds: int = 5) -> None:
    done_file = target.with_suffix(target.suffix + ".done")
    for round_number in range(1, rounds + 1):
        completed = {int(line) for line in done_file.read_text().split()} if done_file.exists() else set()
        ranges = [(offset, min(offset + chunk - 1, size - 1)) for offset in range(0, size, chunk)]
        pending = [r for r in ranges if r[0] not in completed]
        if not pending:
            break
        if completed:
            print(f"  round {round_number}: {len(completed)}/{len(ranges)} chunks already stored", flush=True)
        began = time.time()
        failures = 0
        with open(target, "r+b" if target.exists() else "w+b") as handle:
            handle.truncate(size)

            def record(bounds: tuple[int, int]) -> None:
                fetch_chunk(cdn, bounds[0], bounds[1], handle)
                with open(done_file, "a") as tracker:
                    tracker.write(f"{bounds[0]}\n")

            with ThreadPoolExecutor(max_workers=jobs) as pool:
                futures = {pool.submit(record, bounds): bounds[0] for bounds in pending}
                for index, future in enumerate(as_completed(futures), start=1):
                    try:
                        future.result()
                    except Exception as exc:  # noqa: BLE001 - retried in the next round
                        failures += 1
                        print(f"  chunk {futures[future]} failed: {exc}", file=sys.stderr, flush=True)
                    if index % 20 == 0 or index == len(futures):
                        rate = (index * chunk) / max(time.time() - began, 0.001) / 1024 / 1024
                        print(f"  {index}/{len(futures)} chunks this round ({rate:.1f} MiB/s)",
                              flush=True)
        if failures == 0:
            break
        print(f"  round {round_number}: {failures} chunk(s) failed, retrying", flush=True)
        try:
            cdn.refresh()
        except Exception:  # noqa: BLE001 - a stale URL is retried with the next round
            pass
    if file_digest(target) != digest.split(":", 1)[1]:
        print(f"{digest}: DIGEST MISMATCH (kept for inspection)", file=sys.stderr)
        raise SystemExit(1)
    done_file.unlink(missing_ok=True)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--layout", required=True, type=Path)
    parser.add_argument("--image", required=True)
    parser.add_argument("--chunk-mib", type=int, default=16)
    parser.add_argument("--jobs", type=int, default=24)
    args = parser.parse_args()

    user, password = credentials()
    token = pull_token(user, password)
    layers = manifest_layers(token, args.image)
    blobs = args.layout / "blobs" / "sha256"
    blobs.mkdir(parents=True, exist_ok=True)

    verified: dict[str, bool] = {}

    def complete(layer: dict) -> bool:
        """A pre-truncated file has the right size but not the right bytes, so a
        size check alone would accept a half-written layer."""
        digest = layer["digest"]
        if digest in verified:
            return verified[digest]
        path = blobs / digest.split(":", 1)[1]
        good = (path.exists() and path.stat().st_size == layer["size"]
                and file_digest(path) == digest.split(":", 1)[1])
        verified[digest] = good
        if not good and path.exists():
            print(f"{digest}: present but does not hash to the manifest digest", flush=True)
        return good

    missing = [layer for layer in layers if not complete(layer)]
    if not missing:
        print("every layer is already complete")
        print(DONE_MARKER)
        return 0
    print(f"{len(missing)} layer(s) missing, {sum(l['size'] for l in missing) / 2**30:.2f} GiB", flush=True)

    for layer in sorted(missing, key=lambda item: item["size"]):
        digest = layer["digest"]
        target = blobs / digest.split(":", 1)[1]
        print(f"{digest}: fetching {layer['size'] / 2**30:.2f} GiB", flush=True)
        fetch_layer(Cdn(token, digest), digest, layer["size"], target,
                    args.chunk_mib * 1024 * 1024, args.jobs)
        print(f"{digest}: verified", flush=True)

    print(DONE_MARKER)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
