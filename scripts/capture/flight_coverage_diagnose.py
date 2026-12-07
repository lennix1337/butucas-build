#!/usr/bin/env python3
"""Inspect per-thread retention in an existing VIctory flight JSON, offline.

The flight recorder keeps at most 32,768 X/i events per CPU thread, then
applies a global last-20-second cutoff. A dump's nominal 20-second window is
NOT necessarily 20 seconds of events from a busy or quiet thread. A thread
with fewer than 32,768 visible events is not proven complete either.

All timestamps below remain flight-relative microseconds. `dumped_at_us` is
not a QPC/UTC anchor. Do not use this report to join frames, GPU card rings,
DXGI Presents or displayed scanout, or to estimate a gameplay p95.

Only reads its input; writes a human report or optional JSON to stdout.
"""

from __future__ import annotations

import argparse
from collections import Counter
import json
import math
from pathlib import Path


RING_CAPACITY = 1 << 15  # flight.rs RING_LEN; excludes thread_name metadata.
KEPT_SECONDS = 20.0  # flight.rs KEPT_SECONDS; cutoff is relative to newest event.
ECL_LABELS = ("ExecuteCommandLists", "ExecuteCommandLists (title compute queue)")
ECL_KIND = "cross_thread_handoff_to_completion"
ECL_NOTE = (
    "On victory-send, this X interval starts on victory-submit before Job "
    "handoff and ends after the send job. It includes queueing and other "
    "work; it is NOT ExecuteCommandLists API self wall time."
)


def _tid(value: object) -> int | None:
    return value if isinstance(value, int) and not isinstance(value, bool) and value >= 0 else None


def _time(value: object, label: str) -> float:
    if (isinstance(value, bool) or not isinstance(value, (int, float))
            or not math.isfinite(value) or value < 0):
        raise ValueError(f"{label} must be a nonnegative finite number")
    return float(value)


def analyze(trace: dict, *, ring_capacity: int = RING_CAPACITY) -> dict:
    """Count actual retained X/i events by *named native CPU TID* only.

    A capacity hit proves censorship; absence of a hit never proves a full
    window. `card:` flight metadata are synthetic GPU rings, not CPU threads.
    """
    if not isinstance(ring_capacity, int) or isinstance(ring_capacity, bool) or ring_capacity <= 0:
        raise ValueError("ring_capacity must be a positive integer")
    if not isinstance(trace, dict) or not isinstance(trace.get("traceEvents"), list):
        raise ValueError("expected flight JSON with a traceEvents list")

    metadata = trace.get("otherData") or {}
    if not isinstance(metadata, dict):
        raise ValueError("otherData must be an object")
    dumped = metadata.get("dumped_at_us")
    if dumped is not None:
        dumped = _time(dumped, "otherData.dumped_at_us")
    warnings: list[str] = []
    if dumped is None:
        warnings.append("No dumped_at_us metadata: no dump-relative gap is available")
    if ring_capacity != RING_CAPACITY:
        warnings.append("Nonproduction ring_capacity override: intended for synthetic fixtures only")

    names: dict[int, str] = {}
    for event in trace["traceEvents"]:
        if not isinstance(event, dict) or event.get("ph") != "M" or event.get("name") != "thread_name":
            continue
        tid = _tid(event.get("tid"))
        args = event.get("args")
        name = args.get("name") if isinstance(args, dict) else None
        if tid is None or not isinstance(name, str) or not name.strip():
            warnings.append("Invalid thread_name M metadata ignored")
            continue
        if tid in names and names[tid] != name:
            raise ValueError(f"conflicting thread_name metadata for native TID {tid}")
        names[tid] = name

    gpu = {tid for tid, name in names.items() if name.startswith("card:")}
    cpu = {tid: name for tid, name in names.items() if tid not in gpu}
    counts = {tid: Counter() for tid in cpu}
    first: dict[int, float | None] = dict.fromkeys(cpu)
    last: dict[int, float | None] = dict.fromkeys(cpu)
    ecl = {tid: Counter() for tid in cpu}
    orphans: Counter[int] = Counter()
    without_tid = 0

    for event in trace["traceEvents"]:
        if not isinstance(event, dict) or event.get("ph") not in ("X", "i"):
            continue
        tid = _tid(event.get("tid"))
        if tid is None:
            without_tid += 1
            continue
        if tid in gpu:
            continue  # Card pseudo-rings use the same JSON shape as CPU spans.
        if tid not in cpu:
            orphans[tid] += 1
            continue  # No native thread_name: never guess a CPU role.

        kind = event["ph"]
        start = _time(event.get("ts"), f"TID {tid} event ts")
        duration = _time(event.get("dur"), f"TID {tid} X duration") if kind == "X" else 0.0
        end = start + duration
        if not math.isfinite(end):
            raise ValueError(f"TID {tid} event end is not finite")
        counts[tid][kind] += 1
        first[tid] = start if first[tid] is None else min(first[tid], start)
        last[tid] = end if last[tid] is None else max(last[tid], end)
        if kind == "X" and cpu[tid] == "victory-send" and event.get("name") in ECL_LABELS:
            ecl[tid][event["name"]] += 1

    if not names:
        warnings.append("No thread_name M metadata: timed events cannot be assigned to native CPU threads")
    if orphans:
        warnings.append("Timed events without thread_name M metadata were excluded")
    if without_tid:
        warnings.append("Timed events with invalid or missing native TID were excluded")

    threads = []
    for tid, name in sorted(cpu.items()):
        n_x, n_i = counts[tid]["X"], counts[tid]["i"]
        n = n_x + n_i
        start, end = first[tid], last[tid]
        extent_us = end - start if start is not None and end is not None else None
        if n >= ring_capacity:
            status = "censored"
            reason = ("Per-thread ring capacity reached or exceeded; oldest events may have "
                      "been overwritten even if the global 20-second cutoff is longer")
        elif extent_us is None:
            status = "no_observed_events"
            reason = "No retained X/i events; metadata alone does not establish coverage"
        elif extent_us < KEPT_SECONDS * 1_000_000:
            status = "insufficient_to_claim_20s"
            reason = ("Observed event extent is shorter than the nominal 20-second cutoff; "
                      "this may be a quiet thread, a short capture or missing history")
        else:
            status = "observed_extent_at_least_20s_unverified"
            reason = ("Event extent reaches 20 seconds, but neither a full window nor "
                      "continuity of events is established")
        gap = dumped - end if dumped is not None and end is not None else None
        threads.append({
            "tid": tid, "thread_name": name,
            "x_count": n_x, "instant_count": n_i, "retained_event_count": n,
            "ring_capacity_hit": n >= ring_capacity,
            "first_event_ts_us": start, "last_event_end_us": end,
            "observed_span_us": extent_us,
            "observed_span_seconds": extent_us / 1_000_000 if extent_us is not None else None,
            "last_event_end_to_dump_us": gap,
            "status": status, "reason": reason,
            "ecl_intervals": {
                label: {"count": ecl[tid][label], "kind": ECL_KIND, "note": ECL_NOTE}
                for label in ECL_LABELS if ecl[tid][label]
            },
            "cross_thread_span_start_affects_extent": bool(ecl[tid]),
        })

    if not any(t["retained_event_count"] for t in threads):
        warnings.append("No retained native CPU X/i events were identified")
    return {
        "status": "OBSERVED_CPU_EVENTS_COVERAGE_UNPROVEN" if any(t["retained_event_count"] for t in threads)
                  else "NO_IDENTIFIED_CPU_EVENTS",
        "ring_capacity": ring_capacity, "global_kept_seconds_source_constant": KEPT_SECONDS,
        "dumped_at_us": dumped,
        "metadata_origin": "flight-relative TSC microseconds, not UTC or QPC",
        "coverage_claim": "none: never infer full 20s, QPC frames, gameplay p95 or scanout",
        "excluded_gpu_pseudo_tids": sorted(gpu),
        "unidentified_timed_events_by_tid": dict(sorted(orphans.items())),
        "invalid_or_missing_tid_events": without_tid,
        "threads": threads, "warnings": warnings,
    }


def text_report(result: dict) -> str:
    lines = [f"Flight CPU coverage: {result['status']}",
             f"Nominal global cutoff {result['global_kept_seconds_source_constant']}s; "
             f"per-thread ring capacity {result['ring_capacity']} X/i events",
             f"dumped_at_us={result['dumped_at_us']} (flight-relative, NOT UTC/QPC)",
             f"Coverage: {result['coverage_claim']}"]
    for row in result["threads"]:
        extent = ("unknown" if row["observed_span_seconds"] is None
                  else f"{row['observed_span_seconds']:.6f}s")
        lines.append(f"TID {row['tid']} {row['thread_name']}: X={row['x_count']} "
                     f"i={row['instant_count']} observed={extent} {row['status']}: {row['reason']}")
        for label, ecl in row["ecl_intervals"].items():
            lines.append(f"  {label}: {ecl['count']} {ecl['kind']}; NOT API wall time")
    if result["excluded_gpu_pseudo_tids"]:
        lines.append(f"Excluded card pseudo-rings: {result['excluded_gpu_pseudo_tids']}")
    lines.extend(f"WARNING: {message}" for message in result["warnings"])
    return "\n".join(lines)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("flight_json", type=Path, help="Existing flight trace JSON (never modified)")
    parser.add_argument("--json", action="store_true", help="Print JSON report to stdout only")
    parser.add_argument("--ring-capacity", type=int, default=RING_CAPACITY,
                        help="Override 32768 ONLY for synthetic regression fixtures")
    args = parser.parse_args(argv)
    try:
        with args.flight_json.open(encoding="utf-8") as source:
            result = analyze(json.load(source), ring_capacity=args.ring_capacity)
    except (OSError, json.JSONDecodeError, ValueError) as error:
        parser.exit(2, f"flight coverage: {error}\n")
    print(json.dumps(result, indent=2, ensure_ascii=False) if args.json else text_report(result))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
