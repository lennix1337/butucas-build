#!/usr/bin/env python3
"""Join sampled GPU pass timestamps with exact CPU-present QPC boundaries.

Usage: python -B scripts/capture/gpu_pass_diagnose.py <run-dir-or-game.log> --out <outside-repo-dir>

Requires VICTORY_GPU_PASS_TRACE=1, VICTORY_FRAME_TIMES=1 and VICTORY_FRAME_QPC=1
in the capture. The GPU clock is projected onto QPC by the runtime; this
script does not claim display scanout timing or complete GPU queue occupancy.
"""

from __future__ import annotations

import argparse
from bisect import bisect_left
import csv
import json
import re
from pathlib import Path


TRACE = re.compile(r"\bgpu pass v1 (?P<fields>.*)$")
FRAME_TIMES = re.compile(r"\bframe times, ms: (?P<times>[\d. ]+)$")
FRAME_QPC = re.compile(r"\bframe ends, qpc hz=(?P<hz>\d+): (?P<ticks>[\d ]+)$")
KINDS = {"part", "send", "list", "gap"}
QUEUES = {"direct", "compute"}
COLUMNS = (
    "source_line", "kind", "queue", "label", "frame_hint", "qpc_frame_index",
    "frame_window_status", "start_qpc", "end_qpc", "qpc_hz",
    "duration_ms", "selection", "scope",
)


def percentile(values: list[float], quantile: float) -> float | None:
    if not values:
        return None
    values = sorted(values)
    return values[min(int(quantile * len(values)), len(values) - 1)]


def read_log(path: Path) -> tuple[list[int], int, list[dict], list[str]]:
    """Parse only exact QPC blocks; reject incomplete or frequency-changing batches."""
    ticks: list[int] = []
    hz = 0
    events: list[dict] = []
    issues: list[str] = []
    pending_count: int | None = None
    for source_line, raw in enumerate(path.read_text(encoding="utf-8", errors="replace").splitlines(), 1):
        line = re.sub(r"\x1b\[[0-9;]*m", "", raw)
        frame = FRAME_TIMES.search(line)
        if frame:
            pending_count = len(frame.group("times").split())
            continue
        qpc = FRAME_QPC.search(line)
        if qpc:
            candidate_hz = int(qpc.group("hz"))
            batch = [int(v) for v in qpc.group("ticks").split()]
            if (pending_count is None or candidate_hz <= 0 or len(batch) != pending_count
                    or (hz and hz != candidate_hz)
                    or any(b <= a for a, b in zip(batch, batch[1:]))
                    or (ticks and batch and batch[0] <= ticks[-1])):
                issues.append(f"line {source_line}: incomplete, unordered or incompatible frame QPC batch")
            else:
                hz = candidate_hz
                ticks.extend(batch)
            pending_count = None
            continue
        match = TRACE.search(line)
        if not match:
            continue
        try:
            fields = dict(token.split("=", 1) for token in match.group("fields").split())
            kind = fields["kind"]
            queue = fields["queue"]
            if kind not in KINDS or queue not in QUEUES or not re.fullmatch(r"[a-z0-9_]+", fields["label"]):
                raise ValueError("unknown kind, queue or label")
            first, last, frequency = (int(fields[key]) for key in ("start_qpc", "end_qpc", "qpc_hz"))
            frame_hint = int(fields["frame_hint"])
            if not (0 <= first <= last <= 2**64 - 1 and 0 < frequency <= 2**64 - 1 and frame_hint >= 0):
                raise ValueError("invalid QPC range or frequency")
            if kind != "send" and first == 0:
                raise ValueError("only end-only send stamps may lack a start")
            events.append({
                "source_line": source_line, "kind": kind, "queue": queue,
                "label": fields["label"], "start_qpc": first, "end_qpc": last,
                "frame_hint": frame_hint, "qpc_hz": frequency,
                "selection": fields.get("selected", "sampled_1_in_16_frames"),
            })
        except (ValueError, KeyError) as error:
            issues.append(f"line {source_line}: invalid GPU pass record: {error}")
    return ticks, hz, events, issues


def diagnose(log: Path) -> tuple[list[dict], dict]:
    ticks, hz, events, issues = read_log(log)
    if not ticks or hz <= 0:
        raise ValueError("No valid frame QPC boundaries; enable VICTORY_FRAME_TIMES=1 and VICTORY_FRAME_QPC=1.")
    if not events:
        raise ValueError("No GPU pass records; enable VICTORY_GPU_PASS_TRACE=1 and INFO logging for victory_gpu::gpu_pass.")
    records: list[dict] = []
    groups: dict[str, list[float]] = {}
    for event in events:
        if event["qpc_hz"] != hz:
            issues.append(f"line {event['source_line']}: event/CPU QPC frequencies differ; omitted")
            continue
        end = event["end_qpc"]
        first = event["start_qpc"]
        idx = bisect_left(ticks, end)
        # No QPC boundaries before the first recorded end or after the last.
        # The first interval's left edge is unknowable from this log, so do
        # not fabricate its ownership by assigning it to frame 1.
        status = "within_recorded_window"
        if idx == 0:
            status = "first_window_left_unknown"
        elif idx == len(ticks):
            status = "after_last_recorded_frame"
        elif first != 0 and first < ticks[idx - 1]:
            status = "crosses_cpu_frame_boundary"
        duration = (end - first) * 1000.0 / hz if first else None
        if event["kind"] == "gap":
            scope = "uncovered_between_host_lists_not_proven_queue_idle"
        elif event["kind"] == "send" and first == 0:
            scope = "end_only_no_gpu_duration"
        elif event["kind"] == "list":
            scope = "selected_longest_host_lists_not_full_queue"
        else:
            scope = "sampled_gpu_timestamp_interval"
        row = {
            **event, "qpc_frame_index": idx + 1 if 0 < idx < len(ticks) else "",
            "frame_window_status": status, "duration_ms": duration,
            "scope": scope,
        }
        records.append(row)
        if event["kind"] != "gap" and duration is not None:
            groups.setdefault(f"{event['queue']}/{event['kind']}/{event['label']}", []).append(duration)
    if not records:
        raise ValueError("No GPU records matched the CPU frame QPC frequency; check clock and log source.")
    measures = {
        name: {"count": len(values), "p50_ms": percentile(values, 0.5),
               "p95_ms": percentile(values, 0.95), "max_ms": max(values)}
        for name, values in sorted(groups.items())
    }
    summary = {
        "schema": "victory_gpu_pass_diagnose_v1",
        "source_log": str(log), "cpu_frame_boundaries": len(ticks),
        "qpc_hz": hz, "record_count": len(records), "groups": measures,
        "issues": issues,
        "queue_idle_proven_ms": None,
        "scope": (
            "GPU timestamps are sampled; CPU frame indices come from the containing QPC "
            "presentation window, not from GPU frame ownership. The title frame_hint is "
            "the frame being recorded, not the display frame. Host-list timestamps exclude "
            "other lists/queues and contain only the 32 longest per five-second interval. "
            "Intervals between host lists may include other GPU work and are not idle. "
            "QPC calibration is an approximation with unbounded clock drift; probes and "
            "timestamp resolves have unmeasured overhead. None of this measures scanout."
        ),
    }
    return records, summary


def write_report(records: list[dict], summary: dict, out: Path) -> None:
    out.mkdir(parents=True, exist_ok=True)
    with (out / "gpu_passes.csv").open("w", encoding="utf-8", newline="") as stream:
        writer = csv.DictWriter(stream, fieldnames=COLUMNS, extrasaction="ignore")
        writer.writeheader()
        writer.writerows(records)
    (out / "gpu_pass_summary.json").write_text(json.dumps(summary, indent=2) + "\n", encoding="utf-8")
    lines = [
        "# Sampled GPU passes and CPU frame windows", "",
        f"Recorded CPU frame boundaries: {summary['cpu_frame_boundaries']}; sampled GPU intervals: {summary['record_count']}.",
        "", "| Queue / kind / label | Samples | p50 ms | p95 ms | Maximum ms |",
        "|---|---:|---:|---:|---:|",
    ]
    for name, values in summary["groups"].items():
        lines.append(f"| {name} | {values['count']} | {values['p50_ms']:.3f} | {values['p95_ms']:.3f} | {values['max_ms']:.3f} |")
    lines.extend(["", summary["scope"], "", "Problems:"])
    lines.extend(f"- {issue}" for issue in summary["issues"])
    (out / "gpu_pass_report.md").write_text("\n".join(lines) + "\n", encoding="utf-8")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("run", type=Path, help="game.log or a capture directory containing game.log")
    parser.add_argument("--out", required=True, type=Path, help="diagnosis output outside the repository")
    args = parser.parse_args()
    repository = Path(__file__).resolve().parents[2]
    if args.out.resolve().is_relative_to(repository):
        parser.error("--out must be outside the repository (use VICTORY_DATA_DIR or another data folder)")
    log = args.run / "game.log" if args.run.is_dir() else args.run
    records, summary = diagnose(log)
    write_report(records, summary, args.out)
    print(f"{len(records)} sampled GPU records, {summary['cpu_frame_boundaries']} CPU frame boundaries; {args.out}")


if __name__ == "__main__":
    main()
