"""Qualify a live-ladder capture before using it as a performance reference.

This is offline evidence only. A successful receipt is not a visual verdict,
proof of every input consumed by the title, or displayed-frame timing.
"""
import argparse
import csv
import datetime as dt
import json
import math
import re
import statistics
from pathlib import Path


def text(path):
    return path.read_text(encoding="utf-8-sig", errors="replace")


def read_window(directory):
    start, end = map(int, text(directory / "window").split())
    if end <= start:
        raise ValueError("invalid window")
    return start, end


def focus_evidence(rows, pid, start, end):
    selected = [r for r in rows if start <= int(r["unix_ns"]) / 1e9 < end]
    span = end - start
    ok = len(selected) >= math.floor(span * .8) and all(
        int(r["pid"]) == pid and int(r["foreground_pid"]) == pid for r in selected
    )
    return ok, len(selected)


def settled_goal_evidence(summary, log):
    """Legacy settled-window comparison, never the complete gameplay gate."""
    qpc = summary.get("qpc_interval_statistics", {})
    count = summary["frame_statistics"]["count"]
    complete = qpc.get("complete") is True and qpc.get("count") == count and count >= 100
    selection = summary["frame_selection"]
    complete = complete and selection.get("qpc_utc_estimate") == count and selection.get("selected_window_bracket_edge_ambiguous") == 0
    # A single cumulative nonzero FG count is enough to refuse this run.
    # No counters is unknown, not proof that generated frames are absent.
    fg = re.findall(r"FG-on base presents since start: (\d+); SDK-reported frames presented with FG since start: (\d+)", log)
    fg_off = bool(fg) and all(int(base) == int(shown) == 0 for base, shown in fg)
    p95 = qpc.get("p95_ms") if complete else None
    over = qpc.get("over_50_ms") if complete else None
    return {
        "complete_qpc_intervals": complete, "fg_counters_zero": fg_off,
        "p95_target_ms": 16.667, "max_allowed_ms": 50.0,
        "p95_ms": p95, "over_50_ms": over,
        "p95_pass": p95 is not None and p95 <= 16.667,
        "hitch_pass": over == 0,
        "timing_pass": bool(fg_off and p95 is not None and p95 <= 16.667 and over == 0),
        "scope": "native base-present QPC intervals, not displayed scanouts or visual qualification",
    }


def native_goal_evidence(summary, log):
    """Fail closed on missing full-gameplay evidence, even if settle passes."""
    qpc = summary.get("gameplay_qpc", {})
    complete = qpc.get("complete") is True and qpc.get("count", 0) >= 100
    fg = re.findall(r"FG-on base presents since start: (\d+); SDK-reported frames presented with FG since start: (\d+)", log)
    fg_off = bool(fg) and all(int(base) == int(shown) == 0 for base, shown in fg)
    start = qpc.get("start_unix_ns")
    cutoff = qpc.get("inspection_boundary_unix_ns")
    freezes = []
    if start is not None and cutoff is not None:
        for line in log.splitlines():
            match = re.search(r"\bfreeze: the frame took ([\d.]+) ms", line)
            if not match:
                continue
            try:
                at = dt.datetime.fromisoformat(line.split()[0].replace("Z", "+00:00")).timestamp() * 1e9
            except (ValueError, IndexError):
                complete = False
                continue
            if start <= at <= cutoff:
                freezes.append(float(match.group(1)))
    else:
        complete = False
    p95, over = qpc.get("p95_ms"), qpc.get("over_50_ms")
    p95_pass = complete and p95 is not None and p95 <= 16.667
    hitch_pass = complete and over == 0 and not any(v > 50 for v in freezes)
    return {
        "complete_qpc_intervals": complete, "fg_counters_zero": fg_off,
        "p95_target_ms": 16.667, "max_allowed_ms": 50.0,
        "p95_ms": p95, "over_50_ms": over,
        "freeze_warnings_ms": freezes,
        "p95_pass": p95_pass, "hitch_pass": hitch_pass,
        "timing_pass": bool(fg_off and p95_pass and hitch_pass),
        "coverage": qpc,
        "scope": "full verified gameplay, not displayed scanouts or visual qualification",
    }


def receipt(directory):
    start, end = read_window(directory)
    camera = int(text(directory / "camera-start-unix"))
    pid = int(text(directory / "game.pid"))
    summary = json.loads(text(directory / "frame_diagnose" / "summary.json"))
    stats = summary["frame_statistics"]
    selections = summary["frame_selection"]
    frames = list(csv.DictReader(text(directory / "frame_diagnose" / "frames.csv").splitlines()))
    coverage = sum(float(r["frame_ms"]) for r in frames) / (1000 * (end - start))
    rows = list(csv.DictReader(text(directory / "memory-series.csv").splitlines()))
    focus, focus_samples = focus_evidence(rows, pid, start, end)
    selected_memory = [r for r in rows if start <= int(r["unix_ns"]) / 1e9 < end]
    log = re.sub(r"\x1b\[[0-9;]*m", "", text(directory / "game.log"))
    draw_pattern = re.compile(r"(\d+) draws/frame, ([\d.]+) dropped, (\d+) pipelines being made")
    world = []
    for line in log.splitlines():
        if match := draw_pattern.search(line):
            try:
                stamp = dt.datetime.fromisoformat(line.split()[0].replace("Z", "+00:00")).timestamp()
            except (ValueError, IndexError):
                continue
            if start <= stamp < end:
                world.append(tuple(map(float, match.groups())))
    issues = []
    if (directory / "diagnostic-movement.txt").exists() or "capture movement diagnostic pad phase published" in log:
        issues.append("movement diagnostic is not a rotating ladder control")
    if camera + 30 > start or "capture camera trigger activated" not in log:
        issues.append("camera acknowledgement or 30-second rotating settle missing")
    if not focus:
        issues.append("foreground sampling insufficient or lost focus")
    if stats["count"] < 100 or selections["qpc_utc_estimate"] != stats["count"] or not .95 <= coverage <= 1.05:
        issues.append("QPC window coverage insufficient or fallback used")
    if len(world) < max(1, (end - start) // 5 - 1) or any(d < 1000 for d, _, _ in world):
        issues.append("insufficient gameplay draw evidence in window")
    if any(dropped > 0 or making > 0 for _, dropped, making in world):
        issues.append("pipeline drops or pending builds in window; warmth not proven")
    if re.search(r"unhandled exception|DEVICE_REMOVED|device removed|panicked", log, re.I):
        issues.append("possible crash/device loss; inspect the log")
    goal = native_goal_evidence(summary, log)
    full = summary.get("gameplay_qpc", {})
    if not goal["complete_qpc_intervals"]:
        issues.append("complete gameplay QPC coverage missing")
    else:
        full_focus, _ = focus_evidence(rows, pid, full["start_unix_ns"] / 1e9,
                                       full["last_qpc_end_unix_ns"] / 1e9)
        if not full_focus:
            issues.append("foreground sampling insufficient across full gameplay")
    return {"capture": directory.name, "window": [start, end], "camera_settle_s": start - camera,
            "stats": stats, "qpc_coverage": coverage, "foreground_samples": focus_samples,
            "median_draws": statistics.median([d for d, _, _ in world]) if world else None,
            "max_dropped": max((d for _, d, _ in world), default=None),
            "max_pipelines_making": max((m for _, _, m in world), default=None),
            "median_private_commit_gib": statistics.median(int(r["private_bytes"]) for r in selected_memory) / 2**30 if selected_memory else None,
            "median_working_set_gib": statistics.median(int(r["working_set_bytes"]) for r in selected_memory) / 2**30 if selected_memory and all(r.get("working_set_bytes") for r in selected_memory) else None,
            "sampled_gpu_memory": summary.get("gpu_memory_samples"),
            "system_paging": summary.get("system_paging"),
            "post_window_memory_gib": summary["inputs"].get("post_window_memory_snapshot_gib"),
            "native_goal": goal,
            "settled_window_goal": settled_goal_evidence(summary, log),
            "issues": issues, "eligible_for_visual_review": not issues,
            "camera_control_verified": False,
            "promotion_requires": "independent camera-response and visual verification; input publication alone is insufficient"}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("capture", type=Path)
    args = parser.parse_args()
    result = receipt(args.capture)
    print(json.dumps(result, indent=2))
    return 0 if result["eligible_for_visual_review"] else 2


if __name__ == "__main__":
    raise SystemExit(main())
