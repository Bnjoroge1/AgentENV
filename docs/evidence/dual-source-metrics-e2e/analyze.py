#!/usr/bin/env python3
"""Summarize and assert the dual-source metrics E2E evidence."""
import json
import pathlib
import sys

ROOT = pathlib.Path(__file__).resolve().parent
GIB = 1024**3


def load_samples():
    path = ROOT / "metrics.jsonl"
    if not path.exists():
        raise SystemExit(f"missing {path}")
    text = path.read_text()
    decoder = json.JSONDecoder()
    samples = []
    index = 0
    while index < len(text):
        while index < len(text) and text[index].isspace():
            index += 1
        if index >= len(text):
            break
        sample, index = decoder.raw_decode(text, index)
        samples.append(sample)
    return samples


def by_prefix(samples, prefix):
    return [s for s in samples if s["label"].startswith(prefix)]


def val(sample, key):
    return sample["sample"].get(key)


def report(ok, message):
    print(("PASS  " if ok else "FAIL  ") + message)
    return ok


def main():
    samples = load_samples()
    results = []

    print(f"samples: {len(samples)}")

    # Scenario 1: CPU.
    busy = by_prefix(samples, "cpu_busy")
    idle_after = by_prefix(samples, "cpu_idle_after")
    busy_pcts = [v for s in busy if (v := val(s, "hostCpuPct")) is not None]
    busy_guest = [v for s in busy if (v := val(s, "guestCpuPct")) is not None]
    idle_pcts = [v for s in idle_after if (v := val(s, "hostCpuPct")) is not None]
    peak = max(busy_pcts) if busy_pcts else None
    if peak is not None:
        results.append(report(25 <= peak <= 75, f"1 CPU busy hostCpuPct peak={peak:.1f} (expected ~50, 25..75)"))
        if busy_guest:
            guest_peak = max(busy_guest)
            results.append(report(abs(guest_peak - peak) <= 25,
                                  f"1 guestCpuPct peak={guest_peak:.1f} close to host peak={peak:.1f} (delta<=25)"))
        else:
            results.append(report(False, "1 guestCpuPct missing during busy window"))
        if idle_pcts:
            results.append(report(max(idle_pcts) < 10, f"1 idle hostCpuPct max={max(idle_pcts):.1f} (<10)"))
        else:
            results.append(report(False, "1 idle hostCpuPct missing"))
    else:
        results.append(report(False, "1 no hostCpuPct in cpu_busy samples"))

    # Scenario 2: memory.
    mem_window = by_prefix(samples, "mem_window")
    mem_after = by_prefix(samples, "mem_after")
    used_peaks = [v for s in mem_window if (v := val(s, "guestMemUsedPeak")) is not None]
    resident_peaks = [v for s in mem_window if (v := val(s, "hostMemResidentPeak")) is not None]
    if used_peaks:
        results.append(report(max(used_peaks) >= 2 * GIB, f"2 guestMemUsedPeak max={max(used_peaks)/GIB:.2f} GiB (>=2 GiB)"))
    else:
        results.append(report(False, "2 no guestMemUsedPeak"))
    if resident_peaks:
        results.append(report(max(resident_peaks) >= 2 * GIB, f"2 hostMemResidentPeak max={max(resident_peaks)/GIB:.2f} GiB (>=2 GiB)"))
    else:
        results.append(report(False, "2 no hostMemResidentPeak"))
    after_used = [v for s in mem_after if (v := val(s, "guestMemUsed")) is not None]
    after_host = [v for s in mem_after if (v := val(s, "hostMemResident")) is not None]
    window_host = [v for s in mem_window if (v := val(s, "hostMemResident")) is not None]
    if after_used:
        results.append(report(min(after_used) < 1 * GIB, f"2 guestMemUsed after free min={min(after_used)/GIB:.2f} GiB (<1 GiB)"))
    else:
        results.append(report(False, "2 no guestMemUsed after free"))
    if window_host:
        results.append(report(max(window_host) >= 2 * GIB, f"2 hostMemResident during hold max={max(window_host)/GIB:.2f} GiB (>=2 GiB)"))
    else:
        results.append(report(False, "2 no hostMemResident during hold"))
    # Free page reporting returns freed guest pages to the host promptly, so
    # host resident tracks the guest down. The window peak is what preserves
    # the spike for rightsizing; print the observed retention for the record.
    if after_host:
        print(f"INFO  2 hostMemResident after free max={max(after_host)/GIB:.2f} GiB "
              f"(free page reporting; peak preserved in hostMemResidentPeak)")

    # Window peaks reset between reads (a later peak can be lower).
    def peaks(prefix, key):
        return [v for s in by_prefix(samples, prefix) if (v := val(s, key)) is not None]

    results.append(report(any(b < a for a, b in zip(peaks("cpu_busy", "hostMemResidentPeak"),
                                                    peaks("cpu_busy", "hostMemResidentPeak")[1:])),
                          "win hostMemResidentPeak resets between metrics reads"))
    guest_peaks = peaks("cpu_busy", "guestMemUsedPeak") + peaks("mem_window", "guestMemUsedPeak")
    results.append(report(any(b < a for a, b in zip(guest_peaks, guest_peaks[1:])),
                          "win guestMemUsedPeak resets between metrics reads"))

    # Scenario 3: page cache.
    cache_window = by_prefix(samples, "cache_window")
    caches = [v for s in cache_window if (v := val(s, "guestMemCache")) is not None]
    if caches:
        results.append(report(max(caches) >= 1 * GIB, f"3 guestMemCache max={max(caches)/GIB:.2f} GiB (>=1 GiB)"))
    else:
        results.append(report(False, "3 no guestMemCache"))
    used_during_cache = [v for s in cache_window if (v := val(s, "guestMemUsed")) is not None]
    if used_during_cache:
        results.append(report(max(used_during_cache) < 2 * GIB,
                              f"3 guestMemUsed stays low during cache fill max={max(used_during_cache)/GIB:.2f} GiB (<2 GiB)"))
    else:
        results.append(report(False, "3 no guestMemUsed during cache fill"))

    # Scenario 4: envd down.
    stopped = by_prefix(samples, "envd_stopped")
    restored = by_prefix(samples, "envd_restored")
    stopped_host = [s for s in stopped if val(s, "hostCpuUsec") is not None and val(s, "hostMemResident") is not None]
    stopped_disk = [s for s in stopped if val(s, "guestDiskUsed") is None]
    restored_disk = [s for s in restored if val(s, "guestDiskUsed") is not None]
    results.append(report(bool(stopped) and len(stopped_host) == len(stopped),
                          f"4 host fields present in all {len(stopped)} envd-stopped samples"))
    results.append(report(bool(stopped) and len(stopped_disk) == len(stopped),
                          f"4 guestDisk fields absent in all {len(stopped)} envd-stopped samples ({len(stopped_disk)}/{len(stopped)})"))
    results.append(report(bool(restored_disk), f"4 guestDisk fields return after resume ({len(restored_disk)}/{len(restored)})"))
    stopped_mem = [s for s in stopped if val(s, "guestMemUsed") is not None]
    results.append(report(bool(stopped_mem), f"4 balloon fields present while envd stopped ({len(stopped_mem)}/{len(stopped)})"))

    # Scenario 5: OOM.
    oom = by_prefix(samples, "oom_window")
    oom_before = by_prefix(samples, "oom_before")
    oom_values = [v for s in oom if (v := val(s, "guestOomKills")) is not None]
    before_values = [v for s in oom_before if (v := val(s, "guestOomKills")) is not None]
    if oom_values:
        before = max(before_values) if before_values else 0
        results.append(report(max(oom_values) > before,
                              f"5 guestOomKills {before} -> {max(oom_values)} (incremented)"))
    else:
        results.append(report(False, "5 no guestOomKills during OOM window"))

    # Scenario 6: billing.
    before_path = ROOT / "usage_before.json"
    after_path = ROOT / "usage_after.json"
    if before_path.exists() and after_path.exists():
        before = json.loads(before_path.read_text())
        after = json.loads(after_path.read_text())
        results.append(report(after["cpu"]["usageUsec"] >= before["cpu"]["usageUsec"],
                              f"6 cpu.usageUsec monotonic {before['cpu']['usageUsec']} -> {after['cpu']['usageUsec']}"))
        results.append(report(after["memory"]["peakResidentBytes"] >= before["memory"]["peakResidentBytes"],
                              f"6 peakResidentBytes not reset {before['memory']['peakResidentBytes']} -> {after['memory']['peakResidentBytes']}"))
        results.append(report(after["meterGeneration"] == before["meterGeneration"],
                              f"6 meterGeneration unchanged ({before['meterGeneration']})"))
    else:
        results.append(report(False, "6 usage_before/usage_after missing"))

    passed = sum(1 for r in results if r)
    print(f"\n{passed}/{len(results)} assertions passed")
    return 0 if passed == len(results) else 1


if __name__ == "__main__":
    sys.exit(main())
