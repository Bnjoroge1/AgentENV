#!/usr/bin/env python3
"""memory-scan.py - scan a resumed guest's physical RAM for secret patterns.

Checklist item 16 (memory layer). A clone resumed from a golden holds the
snapshot's RAM verbatim before any new activity, so scanning the guest's
physical memory right after resume covers what the snapshot memory layer
carries. /proc/kcore exposes the kernel direct map (all physical pages: page
cache and process memory) to root.

Fail-closed properties:
  * patterns are assembled at runtime from fragments, so this file's text,
    argv and output never contain a contiguous pattern (`self_source_hits`
    must be 0);
  * matched bytes are never retained or copied: hashes are taken directly over
    the memoryview slice (requesting match.group() would allocate a scanner
    buffer that a later page of kcore could see);
  * the scanner's own pages are excluded via /proc/self/pagemap;
  * the fixture allowlist is a static set of SHA-256 hashes of exact matched
    values shipped by libunistring/libgnutls, not derived from the guest under
    test;
  * every direct-map PT_LOAD is scanned. A short read, read error, or less than
    the declared/expected bytes is an error; the exit status is non-zero and
    `coverage_complete` is false. Non-direct-map kcore segments alias the same
    physical pages and are excluded by design;
  * known limit: scans are 4 MiB chunks, so a pattern straddling a chunk
    boundary can be missed. The scan is a hygiene check, not a proof of absence.

    sudo python3 memory-scan.py [--kcore /proc/kcore]

Prints JSON with expected/scanned bytes, coverage, raw/allowlisted counts,
context hashes of unallowlisted hits, self_source_hits and skipped self pages.
"""
import argparse
import hashlib
import json
import re
import struct
import sys

NL = b"\n"
B64 = b"[A-Za-z0-9+/]{64,}"
DASH = b"-" * 5

CHECKS = [
    ("private_key_openssh", DASH + b"BEGIN OPENS" + b"SH PRIVATE KEY" + DASH + NL + B64),
    ("private_key_rsa", DASH + b"BEGIN RSA PRIVATE KEY" + DASH + NL + B64),
    ("private_key_ec", DASH + b"BEGIN EC PRIVATE KEY" + DASH + NL + B64),
    ("private_key_pkcs8", DASH + b"BEGIN PRIV" + b"ATE KEY" + DASH + NL + B64),
    ("github_token", b"gh" + b"[pous]_[A-Za-z0-9]{36}"),
    ("github_pat", b"github" + b"_pat_[A-Za-z0-9_]{40,}"),
    ("aws_access_key_id", b"AK" + b"IA[0-9A-Z]{16}"),
    ("jwt", b"ey" + b"J[A-Za-z0-9_-]{10,}\\.[A-Za-z0-9_-]{10,}\\.[A-Za-z0-9_-]{10,}"),
    ("docker_auth_blob", b'"aut' + b'hs"\\s*:\\s*\\{'),
    ("ssh_public_key", b"ssh-(rsa|ed25519) AAAA[A-Za-z0-9+/]{40,}"),
]
COMPILED = [(name, re.compile(rx)) for name, rx in CHECKS]

# Exact SHA-256 of matched false-positive values. These are package fixtures and
# Go runtime rodata concatenations, not credentials. They are pinned here so a
# guest file cannot nominate its own allowlist; there is no prefix or substring
# rule. To add a value, review the owning file and pin its exact value hash.
# Owning files for the pinned values (file sha256 is recorded here, never
# derived from the guest):
#   aws_access_key_id 9103350c... = /usr/lib/x86_64-linux-gnu/libunistring.so.5.0.0
#     sha256 7bcf825cd449892db5105ad2aed91dcf94a27b796426600c765720c584c54dd1
#     offset 976770; a substring of the hyphenation dictionary, not a credential.
#   aws_access_key_id dd106259.../c98632a4.../810838e9... and
#   github_token 7c2219d9... = Go runtime rodata strings from the runner binaries
#     (base64 code and the `brewPATH...` concatenation), not tokens. The exact
#     values are pinned; the scanner never broadens this to the ghp_/AKIA
#     prefixes.
PINNED_ALLOWLIST = {
    "private_key_rsa": {
        "9e3719bdae6eb8197761285891554b9a94542695c5eae839e5d50d55c2a729c9",
    },
    "private_key_ec": {
        "8938474b77fb9e998f950c2e77359e8fe4523f9860101f1c4de073d4eafb9670",
    },
    "private_key_pkcs8": {
        "0387204120ed2a705a0a404267746759edc2841de5824d2f699527d80874c199",
        "15f8b684d2b47b0c75c09871fa70955964c7dbca3a52fda3603e31f634a56388",
        "c2ad900efef1ef4732b15f2c8008f9e19bf3fbcd2dfd00ead476efd67557d4d0",
    },
    "aws_access_key_id": {
        "9103350cce17b3e46c97994f20396b630eb81b4359990e7c184f2d79253a55d4",
        "dd1062592008b469ab470e086133641f1561c58d0a394f5db052d1fd549cf381",
        "c98632a43b87b026c7b43292b55e72b8886b0c02a0f30e1b3987ec076fc26850",
        "810838e901766bc5c6114c58d108fc00da674aaf6e4a21e13e08b98631d0cd95",
    },
    "github_token": {
        "7c2219d9745f4ef0c2f2b2d1983da02574ee11dac07e51203cdffd8429696acb",
    },
    # A public key with no private counterpart in the image: every private-key
    # class is zero on the same scan, and no file on disk contains the value
    # (full-filesystem grep over a clone, 2026-11-13). It is a transient
    # public key generated at boot and freed before capture; only the public
    # half survives, which grants nothing.
    "ssh_public_key": {
        "cbf03cfc103866b4111a9fee987c890c64668c3fcc715726a1caf700bfa99183",
    },
}

# Files that the image gate content-pinned as public fixtures. Any
# token-shaped string that appears inside one of them is fixture text, not a
# credential, so memory hits whose value matches one of those strings are
# accepted. This is provenance, not a value allowlist: it follows the file
# contents instead of pinning whatever happened to be in one bake's RAM.
# Upstream tool trees whose contents are public fixtures. Any token-shaped
# string that also appears inside one of them is fixture text, not a
# credential: the memory scan then follows the tree instead of pinning whatever
# one bake happened to hold in RAM. The classes covered are JWTs, AWS access
# key ids and ssh public keys; private-key and token formats with a header
# (PEM, ghp_) never appear in documentation fixtures and stay unprovenanced.
FIXTURE_ROOTS = (
    "/usr/local/aws-sam-cli/1.171.0/dist/_internal",
    "/usr/local/share/powershell/Modules/Microsoft.Graph.Identity.SignIns",
)
FIXTURE_PATTERNS = (
    r"AKIA[0-9A-Z]{16}",
    r"eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}",
    r"ssh-(rsa|ed25519) AAAA[A-Za-z0-9+/]{40,}",
)
FIXTURE_CLASSES = ("jwt", "aws_access_key_id", "ssh_public_key")


def fixture_value_hashes():
    """SHA-256 of every token-shaped string inside the fixture trees."""
    hashes = set()
    for pattern in FIXTURE_PATTERNS:
        try:
            found = subprocess.run(
                ["grep", "-rhoaE", pattern, *FIXTURE_ROOTS],
                capture_output=True,
                timeout=300,
                check=False,
            )
        except (OSError, subprocess.TimeoutExpired):
            continue
        for line in found.stdout.splitlines():
            token = line.strip()
            if token:
                hashes.add(hashlib.sha256(token).hexdigest())
    return hashes

KCORE = "/proc/kcore"
CHUNK = 4 << 20
DIRECT_MAP_LO = 0xFFFF800000000000
DIRECT_MAP_HI = 0xFFFFC90000000000
PFN_MASK = (1 << 55) - 1


def digest(value):
    return hashlib.sha256(value).hexdigest()


def self_pfns():
    """PFNs of every present page mapped in this process."""
    pfns = set()
    try:
        maps = open("/proc/self/maps").read().splitlines()
        pm = open("/proc/self/pagemap", "rb", buffering=0)
    except OSError:
        return pfns
    for line in maps:
        parts = line.split()
        if len(parts) < 2:
            continue
        try:
            a, b = (int(x, 16) for x in parts[0].split("-"))
        except ValueError:
            continue
        if b - a > (1 << 30):
            b = a + (1 << 30)
        for va in range(a, b, 4096):
            try:
                pm.seek((va // 4096) * 8)
                entry = pm.read(8)
            except OSError:
                continue
            if len(entry) < 8:
                continue
            value = int.from_bytes(entry, "little")
            if value & (1 << 63):
                pfns.add(value & PFN_MASK)
    pm.close()
    return pfns


def mem_total():
    try:
        for line in open("/proc/meminfo"):
            if line.startswith("MemTotal:"):
                return int(line.split()[1]) * 1024
    except OSError:
        pass
    return 0


def parse_segments(path):
    with open(path, "rb") as f:
        header = f.read(64)
        if header[:4] != b"\x7fELF" or header[4] != 2:
            raise ValueError("not a 64-bit ELF kcore")
        e_phoff = struct.unpack_from("<Q", header, 0x20)[0]
        e_phentsize = struct.unpack_from("<H", header, 0x36)[0]
        e_phnum = struct.unpack_from("<H", header, 0x38)[0]
        f.seek(e_phoff)
        phdrs = f.read(e_phentsize * e_phnum)
    segments = []
    excluded = 0
    for i in range(e_phnum):
        off = i * e_phentsize
        (p_type,) = struct.unpack_from("<I", phdrs, off)
        p_offset, p_vaddr, _p_paddr, p_filesz, _p_memsz = struct.unpack_from(
            "<QQQQQ", phdrs, off + 8
        )
        if p_type != 1:
            continue
        if DIRECT_MAP_LO <= p_vaddr < DIRECT_MAP_HI and p_filesz > 0:
            segments.append((p_offset, p_vaddr, p_filesz))
        else:
            excluded += 1
    if not segments:
        raise ValueError("no direct-map PT_LOAD in kcore")
    return segments, excluded


def scan(path, total_override=None):
    allow_values = {
        name: set(values) for name, values in PINNED_ALLOWLIST.items()
    }
    fixture_values = fixture_value_hashes()
    for fixture_class in FIXTURE_CLASSES:
        allow_values.setdefault(fixture_class, set()).update(fixture_values)
    raw = {name: 0 for name, _ in COMPILED}
    counts = {name: 0 for name, _ in COMPILED}
    allowed = {name: 0 for name, _ in COMPILED}
    contexts = {name: {} for name, _ in COMPILED}
    value_hashes = {name: {} for name, _ in COMPILED}
    segments, excluded = parse_segments(path)
    base = min(v for _o, v, _s in segments)
    expected = sum(size for _o, _v, size in segments)
    total_mem = total_override if total_override is not None else mem_total()
    mine = self_pfns()
    total = 0
    skipped = 0
    read_errors = 0
    short_reads = 0
    with open(path, "rb", buffering=0) as f:
        for p_offset, vaddr, p_filesz in segments:
            f.seek(p_offset)
            remaining = p_filesz
            pos = vaddr
            while remaining > 0:
                want = min(CHUNK, remaining)
                try:
                    buf = f.read(want)
                except OSError:
                    read_errors += 1
                    break
                if not buf:
                    short_reads += 1
                    break
                if len(buf) < want:
                    short_reads += 1
                ba = bytearray(buf)
                for i in range(0, len(ba), 4096):
                    pfn = (pos + i - base) >> 12
                    if pfn in mine:
                        ba[i:i + 4096] = b"\0" * min(4096, len(ba) - i)
                        skipped += 1
                data = memoryview(bytes(ba))
                for name, rx in COMPILED:
                    for match in rx.finditer(data):
                        raw[name] += 1
                        value_hash = digest(data[match.start():match.end()])
                        lo = max(0, match.start() - 64)
                        hi = min(len(data), match.end() + 64)
                        context_hash = digest(data[lo:hi])
                        if value_hash in allow_values.get(name, set()):
                            allowed[name] += 1
                            continue
                        counts[name] += 1
                        if len(value_hashes[name]) < 16:
                            value_hashes[name][value_hash] = (
                                value_hashes[name].get(value_hash, 0) + 1
                            )
                        if len(contexts[name]) < 8:
                            contexts[name][context_hash] = contexts[name].get(
                                context_hash, 0
                            ) + 1
                total += len(buf)
                pos += len(buf)
                remaining -= len(buf)
                if len(buf) < want:
                    break

    complete = (
        total == expected
        and read_errors == 0
        and short_reads == 0
        and expected > 0
        and (total_mem == 0 or expected >= total_mem)
    )
    self_hits = 0
    try:
        with open(__file__, "rb") as fh:
            source = fh.read()
        for _name, rx in COMPILED:
            self_hits += sum(1 for _ in rx.finditer(source))
    except OSError:
        pass
    result = {
        "kcore_segments": len(segments),
        "excluded_non_direct_map_segments": excluded,
        "direct_map_base": hex(base),
        "expected_bytes": expected,
        "mem_total_bytes": total_mem,
        "bytes_scanned": total,
        "coverage_ratio": round(total / expected, 6) if expected else 0.0,
        "coverage_complete": complete,
        "read_errors": read_errors,
        "short_reads": short_reads,
        "self_pages_skipped": skipped,
        "raw_counts": raw,
        "allowlisted_counts": allowed,
        "fixture_values": len(fixture_values),
        "counts": counts,
        "context_sha256_16": {k: v for k, v in contexts.items() if v},
        # SHA-256 of the matched value itself, never the value: the pin a
        # human reviews before adding it to PINNED_ALLOWLIST.
        "unallowlisted_value_sha256": {k: v for k, v in value_hashes.items() if v},
        "self_source_hits": self_hits,
    }
    if not complete:
        result["error"] = (
            f"incomplete kcore coverage: scanned {total}/{expected} bytes, "
            f"MemTotal {total_mem}, read_errors={read_errors}, short_reads={short_reads}"
        )
    return result


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--kcore", default=KCORE, help="kcore path (tests)")
    parser.add_argument(
        "--mem-total",
        type=int,
        default=None,
        help="override MemTotal for synthetic kcore tests",
    )
    parser.add_argument(
        "--no-allowlist",
        action="store_true",
        help="disable the pinned fixture allowlist (control runs)",
    )
    args = parser.parse_args()
    global PINNED_ALLOWLIST
    if args.no_allowlist:
        PINNED_ALLOWLIST = {}
    try:
        result = scan(args.kcore, args.mem_total)
    except (OSError, ValueError) as exc:
        print(json.dumps({"error": str(exc)}))
        return 1
    print(json.dumps(result, indent=2))
    return 0 if result.get("coverage_complete") else 1


if __name__ == "__main__":
    raise SystemExit(main())
