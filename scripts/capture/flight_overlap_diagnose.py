#!/usr/bin/env python3
"""Observed wall-span union and overlap on anchored base-frame intervals.

This does not reconstruct dependencies, exclusive CPU/GPU busy time or a
critical path. Missing records (including overwritten ring entries) never
establish idle time. Report only intervals inside the common retained span of
the selected thread streams and valid adjacent QPC frame boundaries.
"""

from __future__ import annotations

import argparse
from bisect import bisect_left, bisect_right
import csv
import json
from pathlib import Path

from flight_qpc_join import calibration, number


def union(intervals):
    out = []
    for a, b in sorted(intervals):
        if b <= a:
            continue
        if out and a <= out[-1][1]:
            out[-1] = (out[-1][0], max(b, out[-1][1]))
        else:
            out.append((a, b))
    return out


def duration(intervals):
    return sum(b - a for a, b in intervals)


def quantiles(values):
    s = sorted(values)
    return {f"p{p}": s[min(len(s) - 1, (len(s) * p + 99) // 100 - 1)]
            for p in (50, 95, 99)} if s else {}


def analyze(trace, rows, selectors, *, max_gap_us=10_000_000):
    known = calibration(trace)
    times, ticks = zip(*known)
    hz = number(trace["otherData"].get("qpc_ticks_per_second"), "QPC frequency")
    if hz <= 0:
        raise ValueError("invalid QPC frequency")

    def project(t):
        i = bisect_left(times, t)
        if i < len(times) and times[i] == t:
            return ticks[i]
        if i == 0 or i == len(times) or times[i] - times[i - 1] > max_gap_us:
            return None
        return ticks[i - 1] + (ticks[i] - ticks[i - 1]) * (t - times[i - 1]) / (times[i] - times[i - 1])

    names = {}
    for e in trace["traceEvents"]:
        if e.get("ph") == "M" and e.get("name") == "thread_name":
            name = e["args"]["name"]
            if e["tid"] in names and names[e["tid"]] != name:
                raise ValueError("conflicting thread metadata")
            names[e["tid"]] = name
    streams = set(thread for thread, _ in selectors.values())
    if any(name.startswith("card:") or list(names.values()).count(name) != 1 for name in streams):
        raise ValueError("each selected stream must be one identified CPU thread")
    extent = {name: [] for name in streams}
    spans = {label: [] for label in selectors}
    rejected = {label: 0 for label in selectors}
    for e in trace["traceEvents"]:
        thread = names.get(e.get("tid"))
        if thread not in streams or e.get("ph") not in ("X", "i"):
            continue
        start = number(e.get("ts"), "span time")
        dur = number(e.get("dur", 0), "span duration")
        if dur < 0:
            raise ValueError("negative span duration")
        a, b = project(start), project(start + dur)
        if a is not None and b is not None:
            extent[thread].append((a, b))
        for label, selector in selectors.items():
            if e.get("ph") != "X" or selector != (thread, e.get("name")):
                continue
            if a is None or b is None:
                rejected[label] += 1
            else:
                spans[label].append((a, b))
    if any(not v for v in extent.values()):
        raise ValueError("no anchored events for selected stream")
    lo = max(min(a for a, _ in v) for v in extent.values())
    hi = min(max(b for _, b in v) for v in extent.values())
    spans = {k: union(v) for k, v in spans.items()}
    starts = {k: [a for a, _ in v] for k, v in spans.items()}
    samples = []
    for prev, row in zip(rows, rows[1:]):
        if any(r.get("selection_method") != "qpc_utc_estimate" or r.get("window_bracket_edge_ambiguous") != "False" for r in (prev, row)):
            continue
        if int(row["frame_index"]) != int(prev["frame_index"]) + 1:
            continue
        if float(row["qpc_frequency_hz"]) != hz or float(prev["qpc_frequency_hz"]) != hz:
            raise ValueError("QPC frequency mismatch")
        a, b = int(prev["qpc_end_tick"]), int(row["qpc_end_tick"])
        if b <= a:
            raise ValueError("nonmonotonic frame boundaries")
        if a < lo or b > hi:
            continue
        # Do not bridge a missing frame or interpolate across a large anchor gap.
        if abs((b - a) * 1000 / hz - float(row["frame_ms"])) > 0.11:
            continue
        ia, ib = bisect_right(ticks, a), bisect_left(ticks, b)
        if any(times[i] - times[i - 1] > max_gap_us for i in range(ia, min(ib + 1, len(times)))):
            continue
        clipped = {}
        for label, intervals in spans.items():
            i = max(0, bisect_right(starts[label], a) - 1)
            clipped[label] = [(max(a, x), min(b, y)) for x, y in intervals[i:bisect_left(starts[label], b)] if y > a]
        scale = 1000 / hz
        by_phase = {k: duration(v) * scale for k, v in clipped.items()}
        overlap = {}
        labels = list(clipped)
        for i, x in enumerate(labels):
            for y in labels[i + 1:]:
                overlap[f"{x} & {y}"] = max(0, by_phase[x] + by_phase[y] - duration(union(clipped[x] + clipped[y])) * scale)
        samples.append({"frame_index": int(row["frame_index"]), "frame_ms": (b - a) * scale,
                        "phase_ms": by_phase, "overlap_ms": overlap,
                        "observed_union_ms": duration(union([p for v in clipped.values() for p in v])) * scale})
    return {"status": "OBSERVED_WALL_SPANS_NOT_CRITICAL_PATH", "selected_frame_rows": len(rows),
            "common_extent_qpc": [lo, hi], "anchor_count": len(known), "rejected_unanchored_spans": rejected,
            "frames": len(samples), "frame_ms": quantiles([s["frame_ms"] for s in samples]),
            "phase_ms": {k: quantiles([s["phase_ms"][k] for s in samples]) for k in selectors},
            "overlap_ms": {k: quantiles([s["overlap_ms"][k] for s in samples]) for k in samples[0]["overlap_ms"]} if samples else {},
            "union_ms": quantiles([s["observed_union_ms"] for s in samples]),
            "samples": samples, "limits": "Retained spans only; ring loss, gaps and missing nested spans can undercount. Concurrent wall spans are not exclusive work or removable latency."}


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("flight", type=Path)
    p.add_argument("frames", type=Path)
    p.add_argument("--phase", action="append", required=True, help="label=thread|exact span name")
    args = p.parse_args()
    try:
        selectors = {}
        for phase in args.phase:
            label, pair = phase.split("=", 1)
            thread, span = pair.split("|", 1)
            if label in selectors or not all((label, thread, span)):
                raise ValueError("empty or duplicate phase selector")
            selectors[label] = (thread, span)
        with args.flight.open(encoding="utf-8") as f, args.frames.open(newline="", encoding="utf-8") as c:
            result = analyze(json.load(f), list(csv.DictReader(c)), selectors)
    except (OSError, ValueError, KeyError, TypeError) as error:
        p.exit(2, f"flight overlap refused: {error}\n")
    print(json.dumps(result, indent=2))


if __name__ == "__main__":
    main()
