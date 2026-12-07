#!/usr/bin/env python3
"""Join flight spans to base-frame QPC ticks using *retained* QPC/TSC anchors.

This is an offline diagnostic, not a displayed-frame metric. A flight dump's
relative timestamps and creation time are never substituted for QPC. Each
span must fall wholly between two genuine QPC/TSC anchors and wholly inside
one pair of consecutive base-frame QPC boundaries. Cross-frame and unanchored
spans are reported separately, not assigned or added to a frame. No duration
from one thread is added to another thread's duration.
"""

from __future__ import annotations

import argparse
from bisect import bisect_left
import csv
import json
import math
from pathlib import Path


def number(value, label: str) -> float:
    if isinstance(value, bool) or not isinstance(value, (int, float)) or not math.isfinite(value):
        raise ValueError(f"invalid {label}")
    return float(value)


def anchors(events: list[dict], *, max_bracket_us: float = 200.0) -> list[tuple[float, float]]:
    """Return time(us), QPC tick pairs for actual calibration marks only."""
    found = []
    for event in events:
        if event.get("ph") != "i" or event.get("name") not in (
            "gather: QPC/TSC anchor", "present: QPC/TSC anchor"
        ):
            continue
        args = event.get("args") or {}
        if not isinstance(args, dict) or "qpc_tick" not in args or "tsc_bracket_ticks" not in args:
            continue
        t = number(event.get("ts"), "anchor time")
        q = number(args["qpc_tick"], "anchor QPC")
        bracket = number(args["tsc_bracket_ticks"], "anchor bracket")
        # Conversion uses trace metadata, not a presumed CPU clock frequency.
        found.append((t, q, bracket))
    return found


def calibration(trace: dict, *, max_bracket_us: float = 200.0) -> list[tuple[float, float]]:
    metadata = trace.get("otherData") or {}
    hz = number(metadata.get("ticks_per_second"), "TSC frequency")
    if hz <= 0:
        raise ValueError("invalid TSC frequency")
    selected = [(t, q) for t, q, bracket in anchors(trace["traceEvents"])
                if bracket / hz * 1e6 <= max_bracket_us]
    selected.sort()
    if len(selected) < 2:
        raise ValueError("fewer than two valid retained QPC/TSC anchors; no flight-to-frame claim")
    unique = []
    for t, q in selected:
        if unique and t == unique[-1][0]:
            if abs(q - unique[-1][1]) > 1:
                raise ValueError("conflicting QPC ticks for the same flight time")
            continue
        if unique and q <= unique[-1][1]:
            raise ValueError("QPC anchors are not strictly increasing")
        unique.append((t, q))
    if len(unique) < 2:
        raise ValueError("no two distinct QPC/TSC anchors")
    return unique


def qpc_at(us: float, known: list[tuple[float, float]], *, max_gap_us: float = 10_000_000) -> float | None:
    """Interpolate strictly inside bracketing anchor pair; never extrapolate."""
    times = [x[0] for x in known]
    k = bisect_left(times, us)
    if k < len(known) and known[k][0] == us:
        return known[k][1]
    if k == 0 or k == len(known):
        return None
    t0, q0 = known[k - 1]
    t1, q1 = known[k]
    if t1 <= t0 or t1 - t0 > max_gap_us:
        return None
    return q0 + (q1 - q0) * ((us - t0) / (t1 - t0))


def load_frames(path: Path) -> list[tuple[int, int]]:
    frames = []
    with path.open(newline="", encoding="utf-8") as source:
        for row in csv.DictReader(source):
            if row.get("qpc_end_tick") and row.get("selection_method") == "qpc_utc_estimate":
                frames.append((int(row["qpc_end_tick"]), int(row["frame_index"])))
    frames.sort()
    if len(frames) < 2 or any(frames[i][0] <= frames[i - 1][0] for i in range(1, len(frames))):
        raise ValueError("need at least two strictly increasing QPC frame-end ticks")
    return frames


def join(trace: dict, frames: list[tuple[int, int]], *, phase_prefix: str = "dstorage submit:") -> dict:
    if not isinstance(trace, dict) or not isinstance(trace.get("traceEvents"), list):
        raise ValueError("flight must contain traceEvents array")
    known = calibration(trace)
    ends = [row[0] for row in frames]
    phases: dict[str, list[float]] = {}
    matched: list[dict] = []
    no_anchor = crossing = 0
    for e in trace["traceEvents"]:
        if e.get("ph") != "X" or not isinstance(e.get("name"), str) or not e["name"].startswith(phase_prefix):
            continue
        t = number(e.get("ts"), "phase time")
        dur = number(e.get("dur"), "phase duration")
        if dur < 0:
            raise ValueError("negative phase duration")
        a, b = qpc_at(t, known), qpc_at(t + dur, known)
        if a is None or b is None:
            no_anchor += 1
            continue
        left, right = bisect_left(ends, a), bisect_left(ends, b)
        # Require a known previous frame end: the first interval is unknown.
        if left != right or right == 0 or right >= len(frames) or not (ends[right - 1] <= a <= b <= ends[right]):
            crossing += 1
            continue
        phase = e["name"]
        phases.setdefault(phase, []).append(dur / 1000)
        matched.append({"phase": phase, "tid": e.get("tid"), "frame_index": frames[right][1],
                        "duration_ms": dur / 1000})
    return {"status": "ANCHORED_SAME_FRAME_SPANS_NOT_EXCLUSIVE_CAUSALITY", "anchor_count": len(known),
            "anchor_first_flight_us": known[0][0], "anchor_last_flight_us": known[-1][0],
            "same_frame": matched, "unanchored_span_count": no_anchor, "cross_frame_or_incomplete_count": crossing,
            "phase_samples": {name: {"count": len(ms), "p50_ms": sorted(ms)[len(ms) // 2],
                                     "p95_ms": sorted(ms)[int(.95 * len(ms))]}
                              for name, ms in phases.items()},
            "limits": "No cross-thread aggregation, no GPU busy or displayed scanout; partial per-thread flight rings may be censored"}


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("flight", type=Path)
    parser.add_argument("frames_csv", type=Path)
    parser.add_argument("--phase-prefix", default="dstorage submit:")
    args = parser.parse_args()
    try:
        with args.flight.open(encoding="utf-8") as source:
            trace = json.load(source)
        result = join(trace, load_frames(args.frames_csv), phase_prefix=args.phase_prefix)
    except (OSError, ValueError, KeyError, json.JSONDecodeError) as error:
        parser.exit(2, f"flight QPC join refused: {error}\n")
    print(json.dumps(result, indent=2))


if __name__ == "__main__":
    main()
