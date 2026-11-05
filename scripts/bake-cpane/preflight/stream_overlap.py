#!/usr/bin/env python3
"""stream_overlap.py - offset-aware CRNG clone comparison.

Called by stream-overlap.sh after the sibling streams are read. The search is
deliberately fail-closed: a pair with no positive overlap is reported as
`unproven`, never as independent. The preflight maps `unproven` to FAIL.

The detection floor is MIN_OVERLAP bytes. Anchors are ANCHOR bytes long and are
taken every STRIDE bytes from each side, and both alignments are searched:
  - A ahead of B: B's shared suffix is a substring of A;
  - B ahead of A: A's shared suffix is a substring of B.
An anchor on the grid starts at a multiple of STRIDE. A shared region of length
L can begin just after a stride boundary, so the first grid anchor inside it
starts up to STRIDE-1 bytes in and then needs ANCHOR bytes. A shared region of
at least MIN_OVERLAP + STRIDE - 1 bytes (196607 with the defaults) therefore
always contains a full anchor and cannot be missed by the grid. A shorter
shared run can be missed, so it is reported unproven (fail-closed), never as
independence.
"""
import json
import sys

MIN_STREAM_BYTES = 33554432  # 32 MiB floor for the sample window
MIN_OVERLAP = 131072  # 128 KiB detection floor (documented)
ANCHOR = 8192
STRIDE = 65536


def find_overlap(a, b, min_overlap=MIN_OVERLAP, anchor=ANCHOR, stride=STRIDE):
    """Find a positive shared run with b's anchor searched in a.

    Returns a hit dict or None. A run shorter than min_overlap does not count.
    """
    anchors = 0
    for k in range(0, len(b) - anchor + 1, stride):
        anchors += 1
        pos = a.find(b[k:k + anchor])
        if pos < 0:
            continue
        run = 0
        while pos + run < len(a) and k + run < len(b) and a[pos + run] == b[k + run]:
            run += 1
        if run >= min_overlap:
            return {
                "a_offset": pos,
                "b_offset": k,
                "identical_run": run,
                "anchors": anchors,
            }
    return None


def pair_overlap(a, b, min_overlap=MIN_OVERLAP):
    """Search both alignments; return the positive hit or unproven."""
    forward = find_overlap(a, b, min_overlap=min_overlap)
    if forward is not None:
        return {
            "overlap": forward,
            "direction": "a_b",
            "alignments_searched": 1,
            "unproven": False,
        }
    reverse = find_overlap(b, a, min_overlap=min_overlap)
    if reverse is not None:
        return {
            "overlap": {
                "a_offset": reverse["b_offset"],
                "b_offset": reverse["a_offset"],
                "identical_run": reverse["identical_run"],
                "anchors": reverse["anchors"],
            },
            "direction": "b_a",
            "alignments_searched": 2,
            "unproven": False,
        }
    return {
        "overlap": None,
        "direction": None,
        "alignments_searched": 2,
        "unproven": True,
    }


def main(argv):
    if len(argv) < 5:
        print(
            "usage: stream_overlap.py <outdir> <tag> <bytes> <id> <id> [<id> ...]",
            file=sys.stderr,
        )
        return 2
    outdir, tag, size = argv[1], argv[2], int(argv[3])
    ids = argv[4:]
    if size < MIN_STREAM_BYTES:
        print(
            f"stream window {size} is below the {MIN_STREAM_BYTES}-byte floor",
            file=sys.stderr,
        )
        return 2
    streams = {}
    for sandbox in ids:
        path = f"{outdir}/{tag}.{sandbox}.bin"
        try:
            with open(path, "rb") as fh:
                data = fh.read()
        except OSError as exc:
            print(f"cannot read {path}: {exc}", file=sys.stderr)
            return 3
        if len(data) != size:
            print(f"short stream from {sandbox}: {len(data)}/{size} bytes", file=sys.stderr)
            return 3
        streams[sandbox] = data

    anchors_per_stream = len(range(0, size - ANCHOR + 1, STRIDE))
    result = {
        "tag": tag,
        "bytes_per_stream": size,
        "stream_floor_bytes": MIN_STREAM_BYTES,
        "min_overlap_bytes": MIN_OVERLAP,
        "anchor_bytes": ANCHOR,
        "anchor_stride_bytes": STRIDE,
        "anchors_per_stream_per_alignment": anchors_per_stream,
        "anchor_coverage": round(anchors_per_stream * ANCHOR / size, 6),
        "both_alignments": True,
        "complete": True,
        "pairs": [],
    }
    for x in range(len(ids)):
        for y in range(x + 1, len(ids)):
            item = {"a": ids[x], "b": ids[y]}
            item.update(pair_overlap(streams[ids[x]], streams[ids[y]]))
            result["pairs"].append(item)
    print(json.dumps(result, indent=2))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
