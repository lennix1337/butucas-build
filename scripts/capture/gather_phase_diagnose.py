"""Analyze opt-in VIctory gather subphases, never estimate displayed FPS.

Input: the existing flight Chrome/Perfetto JSON format, augmented only when
VICTORY_SUBMIT_GATHER_FLIGHT=1. Each `gather:` X-span carries its real monotonic
host submission as `args.a`; a QPC/TSC anchor is measured on that same thread.
The anchor is a bounded clock *calibration*, not an identity of a GPU event,
Present, DWM flip, or monitor scanout.

Missing <5us spans are UNKNOWN, not zero. Intervals across threads are never
summed, and source subphases never imply avoidable time without an A/B.
"""

import argparse
import json
import math
from collections import defaultdict
from pathlib import Path


ROOT = "submit: gathering what to ask about"
TOTAL = "gather: total"
ANCHOR = "gather: QPC/TSC anchor"
PHASES = (
    "gather: shadow preparing",
    "gather: pieces send",
    "gather: mips send",
    "gather: prep guard",
    "gather: watch guard",
    "gather: batch reuse",
    "gather: copy spans",
    "gather: fresh marks",
    "gather: plan front",
    "gather: gather ranges",
)
POSITION = {name: n for n, name in enumerate(PHASES)}


def _positive_number(value, what):
    if isinstance(value, bool) or not isinstance(value, (int, float)) or not math.isfinite(value) or value <= 0:
        raise ValueError(f"{what} must be a positive finite number")
    return value


def _percentile(samples, percentage):
    values = sorted(samples)
    return values[max(0, math.ceil(len(values) * percentage / 100) - 1)] if values else None


def analyze(trace: dict) -> dict:
    """Join only on exact thread + monotonic host submission (not frame ordinals)."""
    if not isinstance(trace, dict) or not isinstance(trace.get("traceEvents"), list):
        raise ValueError("expected a flight traceEvents list")
    events = trace["traceEvents"]
    roots = defaultdict(list)
    anchors = defaultdict(list)
    by_submission = defaultdict(list)
    totals = {}

    for event in events:
        if not isinstance(event, dict):
            continue
        name, kind = event.get("name"), event.get("ph")
        if name not in POSITION and name not in (ROOT, TOTAL, ANCHOR):
            continue
        tid = event.get("tid")
        if not isinstance(tid, int) or isinstance(tid, bool):
            raise ValueError("gather event without a valid thread ID")
        at = event.get("ts")
        if not isinstance(at, (float, int)) or not math.isfinite(at) or at < 0:
            raise ValueError("gather event without a valid TSC-relative timestamp")
        if name == ANCHOR:
            if kind != "i":
                raise ValueError("clock anchor is not an instant event")
            args = event.get("args") or {}
            qpc = args.get("qpc_tick")
            width = args.get("tsc_bracket_ticks")
            if not isinstance(qpc, int) or qpc <= 0 or not isinstance(width, int) or width < 0:
                raise ValueError("invalid paired-clock anchor")
            anchors[tid].append((at, qpc, width))
        elif name == ROOT:
            if kind == "X":
                dur = event.get("dur")
                _positive_number(dur, "gather root duration")
                roots[tid].append((at, at + dur))
        elif name == TOTAL:
            if kind != "X":
                raise ValueError("tagged gather total is not a complete interval")
            dur = _positive_number(event.get("dur"), "tagged gather total duration")
            uid = (event.get("args") or {}).get("a")
            if not isinstance(uid, int) or isinstance(uid, bool) or uid <= 0:
                raise ValueError("tagged gather total lacks a monotonic submission UID")
            if uid in totals:
                raise ValueError(f"duplicate tagged gather total {uid}")
            totals[uid] = (tid, at, at + dur)
        else:
            if kind != "X":
                raise ValueError("gather phase was not a complete interval")
            dur = _positive_number(event.get("dur"), "gather phase duration")
            uid = (event.get("args") or {}).get("a")
            if not isinstance(uid, int) or isinstance(uid, bool) or uid <= 0:
                raise ValueError("gather phase lacks a monotonic submission UID")
            by_submission[(tid, uid)].append((at, at + dur, name))

    if not by_submission:
        return {"status": "NO_OPT_IN_PHASE_SPANS", "submissions": 0,
                "note": "No observed gather phases; do not impute zero cost or displayed FPS"}

    meta = trace.get("otherData") or {}
    hz = meta.get("ticks_per_second")
    qpc_hz = meta.get("qpc_ticks_per_second")
    _positive_number(hz, "TSC ticks_per_second")
    _positive_number(qpc_hz, "QPC ticks_per_second")
    global_uids = set()
    submissions = []
    all_phase_ms = defaultdict(list)

    for (tid, uid), entries in sorted(by_submission.items(), key=lambda item: item[0][1]):
        if uid in global_uids:
            raise ValueError(f"submission {uid} seen on different threads")
        global_uids.add(uid)
        entries.sort()
        names = set()
        total_us = 0.0
        for i, (start, end, name) in enumerate(entries):
            if name in names:
                raise ValueError(f"duplicate {name} within submission {uid}")
            names.add(name)
            if i and start < entries[i - 1][1] - 0.2:
                raise ValueError(f"overlapping gather subphases in submission {uid}")
            if i and POSITION[name] < POSITION[entries[i - 1][2]]:
                raise ValueError(f"out-of-order gather phases in submission {uid}")
            elapsed_ms = (end - start) / 1000
            total_us += end - start
            all_phase_ms[name].append(elapsed_ms)

        first, last = entries[0][0], entries[-1][1]
        tagged = totals.get(uid)
        if tagged is not None and tagged[0] != tid:
            raise ValueError(f"tagged gather total has wrong thread for {uid}")
        if tagged is not None and (tagged[1] > first + 0.2 or tagged[2] < last - 0.2):
            raise ValueError(f"phase lies beyond its tagged gather total for {uid}")
        # The old untagged parent is an independent check, not an identity.
        parent = [(a, b) for a, b in roots[tid] if a <= first + 0.2 and b >= last - 0.2]
        if len(parent) > 1:
            raise ValueError(f"ambiguous old parent gather interval for {uid}")
        parent_us = tagged[2] - tagged[1] if tagged is not None else None
        if parent_us is not None and total_us > parent_us + 0.3:
            raise ValueError(f"subphases exceed parent interval for {uid}")

        # QPC marks have no submission UID. A clock match is allowed only
        # within the tagged total span on the same thread, exactly once.
        possibilities = [(ts, tick, width) for ts, tick, width in anchors[tid]
                         if tagged is not None and tagged[1] - 0.2 <= ts <= tagged[2] + 0.2]
        clock = None
        if len(possibilities) > 1:
            raise ValueError(f"ambiguous clock anchors within submission {uid}")
        if possibilities:
            ts, tick, width = possibilities[0]
            if ts > first + 0.2:
                raise ValueError(f"clock anchor after first phase of submission {uid}")
            clock = {"qpc_anchor_tick": tick, "anchor_tsc_relative_us": ts,
                     "tsc_bracket_ticks_at_least": width,
                     "approximate_first_phase_qpc_tick": round(tick + (first - ts) * qpc_hz / 1e6),
                     "not_a_present_or_display_timestamp": True}

        submissions.append({"submission_uid": uid, "thread_id": tid,
                            "phases_ms": {name: (end - start) / 1000 for start, end, name in entries},
                            "measured_phase_sum_ms": total_us / 1000,
                            "parent_gather_ms": parent_us / 1000 if parent_us is not None else None,
                            "unattributed_parent_ms": max(0.0, (parent_us - total_us) / 1000)
                            if parent_us is not None else None,
                            "clock": clock})

    distribution = {name: {"observed": len(samples), "p50_ms": _percentile(samples, 50),
                           "p95_ms": _percentile(samples, 95), "max_ms": max(samples)}
                    for name, samples in all_phase_ms.items()}
    return {"status": "OBSERVED_OPT_IN_SUBPHASES", "submissions": len(submissions),
            "parent_covered": sum(s["parent_gather_ms"] is not None for s in submissions),
            "clock_anchored": sum(s["clock"] is not None for s in submissions),
            "tagged_total_without_retained_subphases": len(set(totals) - global_uids),
            "distribution": distribution, "details": submissions,
            "limits": ["CPU subphases, not GPU execution, Present or scanout",
                       "Short (<5us) or missing subphases are unknown, not zero",
                       "QPC estimates are approximate; no frame or display ID is inferred",
                       "No phase duration is a demonstrated removable FPS cost"]}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("flight_json", type=Path, help="Existing Chrome flight JSON with opt-in gather spans")
    args = parser.parse_args()
    result = analyze(json.loads(args.flight_json.read_text(encoding="utf-8")))
    print(json.dumps(result, indent=2))


if __name__ == "__main__":
    main()
