#!/usr/bin/env python3
"""Correlate captured QPC intervals with read-only ETW CPU scheduling evidence.

Usage:
    python -B scripts/capture/cpu_chain_diagnose.py <capture-dir>
    python -B scripts/capture/cpu_chain_diagnose.py <capture-dir> --xperf-dump <existing-dump.txt>

The first form streams xperf's dumper of an existing cpu-hardfault.etl; it
never records a new trace. The second consumes a previously exported xperf
dumper text file, with --etw-start-utc supplied if no ETL is available.
No flight event is put on a QPC timeline: its clock has no proved UTC origin.
This is temporal association, not a proof that any wait caused a slow frame.
"""

from __future__ import annotations

import argparse
from bisect import bisect_right
import csv
from datetime import datetime, timezone
import json
import math
from pathlib import Path
import re
import shutil
import subprocess
import sys
from typing import Any, Iterable

from flight_overlap_diagnose import analyze as flight_overlap


START = re.compile(r"Start time \(UTC\)\s*:\s*(\d{4}/\d\d/\d\d:\d\d:\d\d:\d\d\.\d+)")
LOST = re.compile(r"Total # Lost (Events|Buffers)\s*:\s*(\d+)")
PID = re.compile(r"\(\s*(\d+)\s*\)\s*$")
CLASSES = ("submit", "send", "relay", "list", "heap_sync", "other_layer", "unidentified")
METRICS = tuple(f"{state}_{role}_ms" for state in ("blocked", "ready", "running") for role in CLASSES)
FRAME_FIELDS = ("frame_index", "block_id", "frame_ms", "frame_end_utc_estimate",
                "etw_covered_ms", "hard_faults", "hard_fault_bytes", "translation_observed_wall_ms", *METRICS)


def epoch_us(value: str) -> int:
    """Exact microsecond epoch for an ISO UTC instant or xperf's UTC stamp."""
    value = value.strip()
    if "/" in value:
        value = value.replace("/", "-", 2).replace(":", "T", 1).replace("+UTC", "")
        value += "Z"
    if value.endswith("Z"):
        value = value[:-1] + "+00:00"
    stamp = datetime.fromisoformat(value)
    if stamp.tzinfo is None or stamp.utcoffset() is None:
        raise ValueError(f"UTC offset missing: {value!r}")
    stamp = stamp.astimezone(timezone.utc)
    days = (stamp.date() - datetime(1970, 1, 1, tzinfo=timezone.utc).date()).days
    return (days * 86400 + stamp.hour * 3600 + stamp.minute * 60 + stamp.second) * 1000000 + stamp.microsecond


def utc(us: int) -> str:
    from datetime import timedelta
    return (datetime(1970, 1, 1, tzinfo=timezone.utc) +
            timedelta(microseconds=us)).isoformat(timespec="microseconds").replace("+00:00", "Z")


def finite(value: Any, *, default: float | None = None) -> float | None:
    try:
        number = float(value)
    except (TypeError, ValueError):
        return default
    return number if math.isfinite(number) else default


def read_frames(folder: Path) -> tuple[list[dict[str, Any]], dict[str, Any]]:
    source = folder / "frame_diagnose"
    with (source / "summary.json").open(encoding="utf-8") as file:
        summary = json.load(file)
    if summary.get("schema_version") != 1:
        raise ValueError("Unknown frame_diagnose schema; run the compatible frame diagnosis first.")
    frames = []
    with (source / "frames.csv").open(newline="", encoding="utf-8-sig") as file:
        for raw in csv.DictReader(file):
            if (raw.get("selection_method") != "qpc_utc_estimate"
                or not raw.get("qpc_end_tick") or not raw.get("frame_at_utc_estimate")):
                continue
            duration = finite(raw.get("frame_ms"))
            error = finite(raw.get("utc_estimate_uncertainty_ms"))
            if duration is None or duration <= 0 or error is None or error < 0:
                continue
            delta = finite(raw.get("qpc_delta_from_previous_in_block_ms"))
            # The log rounds frame_ms to 0.1 ms. A discrepant QPC delta
            # indicates a corrupt or mixed batch; exclude that interval.
            if delta is not None and abs(delta - duration) > .2:
                continue
            end = epoch_us(raw["frame_at_utc_estimate"])
            start = end - round(duration * 1000)
            if frames and start < frames[-1]["end_us"] - 250:
                # Discard overlapping or nonmonotonic QPC rows.
                continue
            row = {
                "frame_index": int(raw["frame_index"]),
                "block_id": int(raw["block_id"]),
                "frame_ms": duration,
                "frame_end_utc_estimate": raw["frame_at_utc_estimate"],
                "start_us": start,
                "end_us": end,
                "qpc_bracket_half_ms": error,
                "etw_covered_ms": 0.0,
                "hard_faults": 0,
                "hard_fault_bytes": 0,
            }
            row.update(dict.fromkeys(METRICS, 0.0))
            frames.append(row)
    if not frames:
        raise ValueError("No usable UTC-anchored QPC frame intervals; no frame-level ETW join is valid.")
    return frames, summary


def trace_header(text: str) -> tuple[int, dict[str, int]]:
    match = START.search(text)
    if not match:
        raise ValueError("xperf tracestats did not provide its precise UTC start.")
    lost = {name.lower(): int(count) for name, count in LOST.findall(text)}
    if set(lost) != {"events", "buffers"}:
        raise ValueError("xperf tracestats did not report both ETW loss counters.")
    return epoch_us(match.group(1)), lost


def role(name: str) -> str:
    name = name.lower().strip()
    if name == "victory-submit":
        return "submit"
    if name == "victory-send":
        return "send"
    if name == "victory-relay":
        return "relay"
    if name.startswith("victory-list-"):
        return "list"
    if name == "victory-heap-sync":
        return "heap_sync"
    if name.startswith("victory-"):
        return "other_layer"
    return "unidentified"  # Never call unnamed game-process threads 'title'.


def native_pid(text: str) -> int | None:
    match = PID.search(text)
    return int(match.group(1)) if match else None


def thread_names(folder: Path, pid: int) -> dict[int, str]:
    """Flight M events have native TIDs, but no known UTC origin for their X spans."""
    paths = sorted(folder.glob(f"flight-{pid}-at-*.json"))
    names: dict[int, str] = {}
    for path in paths[-1:]:
        if path.stat().st_size > 80 * 1024 * 1024:
            continue
        with path.open(encoding="utf-8") as file:
            data = json.load(file)
        for item in data.get("traceEvents", []):
            if item.get("ph") == "M" and item.get("name") == "thread_name":
                name = item.get("args", {}).get("name")
                tid = item.get("tid")
                if isinstance(name, str) and isinstance(tid, int):
                    names[tid] = name
    return names


def rows(lines: Iterable[str]) -> Iterable[list[str]]:
    """xperf dumper rows; header and stacks are intentionally discarded."""
    header = False
    for line in lines:
        if line.startswith("BeginHeader"):
            header = True
            continue
        if header:
            if line.startswith("EndHeader"):
                header = False
            continue
        if not line.lstrip().startswith(("CSwitch,", "ReadyThread,", "HardFault,", "ThreadName,")):
            continue
        try:
            fields = next(csv.reader([line], skipinitialspace=True))
        except csv.Error:
            continue
        fields = [field.strip() for field in fields]
        if fields and fields[0] in {"CSwitch", "ReadyThread", "HardFault", "ThreadName"}:
            yield fields


class Chain:
    def __init__(self, frames: list[dict[str, Any]], start_us: int, end_us: int, pid: int,
                 names: dict[int, str]) -> None:
        self.frames = frames
        self.ends = [frame["end_us"] for frame in frames]
        self.start_us, self.end_us, self.pid = start_us, end_us, pid
        self.names = names
        self.off: dict[int, tuple[int, str, str]] = {}
        self.on_cpu: dict[int, int] = {}
        self.ready: dict[int, int] = {}
        self.seen = {"cswitch": 0, "ready": 0, "hard_fault": 0, "thread_name": 0}
        self.faults_by_role: dict[str, int] = {}
        self.wait_reasons: dict[str, float] = {}
        self.last_event_us = start_us

    def slice(self, a: int, b: int, key: str) -> None:
        a, b = max(a, self.start_us), min(b, self.end_us)
        if a >= b:
            return
        i = bisect_right(self.ends, a)
        while i < len(self.frames):
            frame = self.frames[i]
            if frame["start_us"] >= b:
                break
            overlap = min(b, frame["end_us"]) - max(a, frame["start_us"])
            if overlap > 0:
                frame[key] += overlap / 1000.0
            i += 1

    def point(self, at: int, count: int) -> None:
        if at < self.start_us or at >= self.end_us:
            return
        i = bisect_right(self.ends, at)
        if i < len(self.frames) and self.frames[i]["start_us"] <= at:
            self.frames[i]["hard_faults"] += 1
            self.frames[i]["hard_fault_bytes"] += max(0, count)

    def feed(self, values: list[str]) -> None:
        kind = values[0]
        try:
            at = self.start_us + round(float(values[1]))
        except (ValueError, IndexError):
            return
        if at < self.last_event_us - 5000:
            # xperf may interleave stacks, but the events we consume should
            # be chronological. A 5ms reorder would poison a wait interval.
            raise ValueError("xperf event timestamps are not chronological.")
        self.last_event_us = max(self.last_event_us, at)
        if kind == "ThreadName" and len(values) >= 5 and native_pid(values[2]) == self.pid:
            try:
                self.names[int(values[3])] = values[4]
                self.seen["thread_name"] += 1
            except ValueError:
                pass
        elif kind == "ReadyThread" and len(values) >= 6 and native_pid(values[4]) == self.pid:
            try:
                tid = int(values[5])
                if tid in self.off and self.off[tid][0] <= at:
                    self.ready[tid] = at
                    self.seen["ready"] += 1
            except ValueError:
                pass
        elif kind == "HardFault" and len(values) >= 8 and native_pid(values[2]) == self.pid:
            try:
                self.point(at, int(values[6], 0))
                self.seen["hard_fault"] += 1
                group = role(self.names.get(int(values[3]), ""))
                self.faults_by_role[group] = self.faults_by_role.get(group, 0) + 1
            except ValueError:
                pass
        elif kind == "CSwitch" and len(values) >= 14:
            try:
                new_pid, old_pid = native_pid(values[2]), native_pid(values[8])
                new_tid, old_tid = int(values[3]), int(values[9])
            except ValueError:
                return
            self.seen["cswitch"] += int(new_pid == self.pid or old_pid == self.pid)
            if old_pid == self.pid:
                since = self.on_cpu.pop(old_tid, None)
                if since is not None and at >= since:
                    self.slice(since, at, f"running_{role(self.names.get(old_tid, ''))}_ms")
            if new_pid == self.pid:
                self.on_cpu[new_tid] = at
                prev = self.off.pop(new_tid, None)
                ready_at = self.ready.pop(new_tid, None)
                if prev and at >= prev[0]:
                    old_at, old_state, reason = prev
                    target_role = role(self.names.get(new_tid, ""))
                    if old_state == "Waiting" and ready_at is not None and old_at <= ready_at <= at:
                        self.slice(old_at, ready_at, f"blocked_{target_role}_ms")
                        self.slice(ready_at, at, f"ready_{target_role}_ms")
                        if target_role == "submit":
                            label = reason or "unspecified"
                            self.wait_reasons[label] = self.wait_reasons.get(label, 0) + (ready_at - old_at) / 1000
                    elif old_state == "Ready":
                        self.slice(old_at, at, f"ready_{target_role}_ms")
            if old_pid == self.pid:
                self.off[old_tid] = (at, values[12], values[13])
                self.ready.pop(old_tid, None)

    def finish(self) -> None:
        for frame in self.frames:
            frame["etw_covered_ms"] = max(
                0.0, (min(frame["end_us"], self.end_us) -
                       max(frame["start_us"], self.start_us)) / 1000.0
            )


def percentile(values: list[float], proportion: float) -> float | None:
    return sorted(values)[min(len(values) - 1, int(proportion * len(values)))] if values else None


def analysis(frames: list[dict[str, Any]], chain: Chain, source: dict[str, Any],
             lost: dict[str, int], capture_summary: dict[str, Any]) -> dict[str, Any]:
    chain.finish()
    covered = [f for f in frames if f["etw_covered_ms"] >= f["frame_ms"] - .15]
    slow_cut = percentile([f["frame_ms"] for f in covered], .95)
    slow = [f for f in covered if slow_cut is not None and f["frame_ms"] >= slow_cut]
    fast_cut = percentile([f["frame_ms"] for f in covered], .5)
    fast = [f for f in covered if fast_cut is not None and f["frame_ms"] <= fast_cut]
    def avg(items: list[dict[str, Any]], key: str) -> float | None:
        return sum(float(r[key]) for r in items) / len(items) if items else None
    deltas = {
        key: round(avg(slow, key) - avg(fast, key), 3)
        for key in METRICS
    } if slow and fast else {}
    blocks: list[dict[str, Any]] = []
    for block_id in sorted({f["block_id"] for f in frames}):
        items = [f for f in covered if f["block_id"] == block_id]
        if items:
            blocks.append({
                "block_id": block_id, "covered_frames": len(items),
                "frame_p95_ms": percentile([f["frame_ms"] for f in items], .95),
                "hard_faults": sum(f["hard_faults"] for f in items),
                "submit_blocked_ms": round(sum(f["blocked_submit_ms"] for f in items), 3),
                "submit_ready_ms": round(sum(f["ready_submit_ms"] for f in items), 3),
                "unidentified_blocked_ms": round(sum(f["blocked_unidentified_ms"] for f in items), 3),
            })
    return {
        "schema_version": 1,
        "capture": capture_summary.get("capture"),
        "source": source, "trace_lost": lost,
        "qpc_frames_selected": len(frames), "etw_fully_covered_frames": len(covered),
        "etw_covered_p95_ms": percentile([f["frame_ms"] for f in covered], .95),
        "whole_capture_p95_ms": capture_summary.get("frame_statistics", {}).get("p95_ms"),
        "slow_frames_in_etw": len(slow), "fast_frames_in_etw": len(fast),
        "etw_hard_faults_in_qpc_frames": sum(f["hard_faults"] for f in covered),
        "etw_bytes_faulted_in_qpc_frames": sum(f["hard_fault_bytes"] for f in covered),
        "etw_events_seen_for_process": chain.seen,
        "etw_hard_faults_by_thread_role": chain.faults_by_role,
        "submit_blocked_by_reason_ms": dict(sorted(chain.wait_reasons.items(), key=lambda x: -x[1])),
        "slow_minus_fast_mean_ms": deltas, "blocks": blocks,
        "decision": "NO-GO",
        "decision_reason": (
            "Temporal overlap is observational; xperf ReadyThread/CSwitch spans are not "
            "an end-to-end dependency graph or a tested removable CPU cost. Submit's "
            "WrAlertByThreadId blocking may be an idle handover, not a frame stall. "
            "An ETW subset is not the whole-run p95 and hard faults do not prove a "
            "critical-path delay."
        ),
        "limits": [
            "QPC UTC estimates depend on independent Windows wall-clock calibration; "
            "bracket width does not bound cross-clock drift or clock adjustments.",
            "Only completed Waiting->ReadyThread->CSwitch cycles count blocked time; "
            "missing ReadyThread events are omitted, never guessed.",
            "Running, blocked and ready times across threads overlap and cannot be summed "
            "into a frame's critical-path cost.",
            "Unidentified process threads include title, runtime and auxiliary threads; "
            "thread names are not guessed.",
            "ETW HardFault event timestamp is associated with its overlapping frame, "
            "but faulted bytes and I/O elapsed time are not frame-wall savings.",
            "ETW covers only its measured subwindow; no claim about displayed scanout.",
            "Optional flight spans use retained QPC/TSC anchors, not ETW wall-clock calibration.",
        ],
    }


def report(result: dict[str, Any]) -> str:
    fmt = lambda n: "n/a" if n is None else f"{n:.3f}"
    lines = [
        f"# Offline CPU chain: {result['capture']}", "",
        f"Decision: **{result['decision']}**. {result['decision_reason']}", "",
        f"ETW complete QPC frames {result['etw_fully_covered_frames']} of "
        f"{result['qpc_frames_selected']}; subset p95 {fmt(result['etw_covered_p95_ms'])} ms; "
        f"whole capture p95 {fmt(result['whole_capture_p95_ms'])} ms.",
        f"ETW faults located in covered frame intervals: "
        f"{result['etw_hard_faults_in_qpc_frames']}; bytes "
        f"{result['etw_bytes_faulted_in_qpc_frames']}.",
        "Process hard faults by thread role (entire ETW): " +
        ", ".join(f"{group} {count}" for group, count in
                  sorted(result["etw_hard_faults_by_thread_role"].items(),
                         key=lambda entry: -entry[1])) + ".",
        f"ETW lost events/buffers: {result['trace_lost'].get('events')}/"
        f"{result['trace_lost'].get('buffers')}.",
        "Submit blocking by reason (entire ETW, all frame intervals): " +
        ", ".join(f"{reason} {duration:.1f} ms" for reason, duration in
                  list(result["submit_blocked_by_reason_ms"].items())[:6]) + ".",
        "", "## Mean CPU time in slowest 5% minus fastest 50% of covered frames", "",
        "Different threads run or wait simultaneously; these differences are "
        "associations, not additive savings or p95 gains.", "",
        "| Event / thread class | Difference (ms per frame) |", "|---|---:|",
    ]
    for key, value in sorted(result["slow_minus_fast_mean_ms"].items(), key=lambda x: -abs(x[1])):
        lines.append(f"| {key} | {value:+.3f} |")
    lines.extend(["", "## Blocks overlapping ETW", "",
                  "| Block | QPC frames | p95 (ms) | process faults | submit blocked (ms total) | submit ready (ms total) |",
                  "|---:|---:|---:|---:|---:|---:|"])
    for row in result["blocks"]:
        lines.append(
            f"| {row['block_id']} | {row['covered_frames']} | {fmt(row['frame_p95_ms'])} "
            f"| {row['hard_faults']} | {fmt(row['submit_blocked_ms'])} | {fmt(row['submit_ready_ms'])} |"
        )
    if "translation" in result:
        lines.extend(["", f"Frames covered by ETW and selected flight streams: "
                      f"{result['translation']['frames_with_etw_and_flight']}. "
                      "See `translation_observed_wall_ms` and `hard_faults` in `frames.csv`. "
                      "Blank translation cells lack common coverage."])
    lines.extend(["", "## Limitations", ""])
    lines.extend(f"- {item}" for item in result["limits"])
    return "\n".join(lines) + "\n"


def write(result: dict[str, Any], frames: list[dict[str, Any]], folder: Path) -> None:
    folder.mkdir(parents=True, exist_ok=True)
    with (folder / "frames.csv").open("w", newline="", encoding="utf-8") as file:
        out = csv.DictWriter(file, fieldnames=FRAME_FIELDS, extrasaction="ignore")
        out.writeheader()
        out.writerows(frames)
    with (folder / "blocks.csv").open("w", newline="", encoding="utf-8") as file:
        columns = ("block_id", "covered_frames", "frame_p95_ms", "hard_faults",
                   "submit_blocked_ms", "submit_ready_ms", "unidentified_blocked_ms")
        out = csv.DictWriter(file, fieldnames=columns)
        out.writeheader()
        out.writerows(result["blocks"])
    (folder / "summary.json").write_text(json.dumps(result, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    (folder / "report.md").write_text(report(result), encoding="utf-8")


def join_translation(flight: Path, frame_csv: Path, frames: list[dict[str, Any]], pid: int,
                     threads: list[str]) -> dict[str, Any]:
    # The capture copies dumps only from its verified runner PID. Do not
    # combine a different run's QPC anchors with this frame series.
    if not re.fullmatch(rf"flight-{pid}-[A-Za-z0-9_-]+-\d+\.json", flight.name):
        raise ValueError("Flight dump filename does not match the capture PID.")
    if not threads or len(set(threads)) != len(threads):
        raise ValueError("Select one or more distinct translation thread names.")
    with flight.open(encoding="utf-8") as f, frame_csv.open(newline="", encoding="utf-8-sig") as c:
        overlap = flight_overlap(json.load(f), list(csv.DictReader(c)),
                                 {t: (t, "translating a list's calls") for t in threads})
    indexed = {s["frame_index"]: s["observed_union_ms"] for s in overlap["samples"]}
    count = 0
    for frame in frames:
        if frame["etw_covered_ms"] >= frame["frame_ms"] - .15 and frame["frame_index"] in indexed:
            frame["translation_observed_wall_ms"] = round(indexed[frame["frame_index"]], 3)
            count += 1
    return {"dump": flight.name, "threads": threads, "frames_with_etw_and_flight": count,
            "anchor_count": overlap["anchor_count"], "rejected_unanchored_spans": overlap["rejected_unanchored_spans"],
            "limits": overlap["limits"]}


def run(capture: Path, output: Path, dump: Path | None = None,
        override_start: str | None = None,
        translation: tuple[Path, list[str]] | None = None) -> dict[str, Any]:
    if output.resolve() == Path(__file__).resolve().parent or Path(__file__).resolve().parent in output.resolve().parents:
        raise ValueError("Analysis outputs must be outside the source scripts folder.")
    frames, summary = read_frames(capture)
    pid = int((capture / "game.pid").read_text(encoding="ascii").strip())
    etl = capture / "cpu-hardfault.etl"
    if not etl.exists() and not (dump and override_start):
        raise ValueError("An existing ETL is required, or provide --xperf-dump and --etw-start-utc.")
    if etl.exists():
        stats = subprocess.run(["xperf", "-i", str(etl), "-a", "tracestats"],
                               capture_output=True, text=True, timeout=60, check=True)
        start_us, lost = trace_header(stats.stdout)
    else:
        start_us, lost = epoch_us(override_start), {"events": -1, "buffers": -1}
    # Source time and size are trace metadata, never the WPR command's
    # integer-second start timestamp.
    end_us = start_us + 24 * 3600 * 1000000 if not etl.exists() else None
    if etl.exists():
        end_match = re.search(r"End time \(UTC\)\s*:\s*(\d{4}/\d\d/\d\d:\d\d:\d\d:\d\d\.\d+)", stats.stdout)
        if not end_match:
            raise ValueError("Missing ETW end timestamp.")
        end_us = epoch_us(end_match.group(1))
    chain = Chain(frames, start_us, end_us, pid, thread_names(capture, pid))
    if dump:
        with dump.open(encoding="utf-8", errors="replace") as stream:
            for item in rows(stream):
                chain.feed(item)
    else:
        if not shutil.which("xperf"):
            raise ValueError("Windows Performance Toolkit xperf is required; alternatively pass --xperf-dump.")
        process = subprocess.Popen(
            ["xperf", "-i", str(etl), "-a", "dumper"],
            stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            text=True, errors="replace", bufsize=1,
        )
        try:
            assert process.stdout is not None
            for item in rows(process.stdout):
                chain.feed(item)
        except BaseException:
            process.kill()
            process.wait()
            raise
        finally:
            if process.stdout:
                process.stdout.close()
        errors = process.stderr.read() if process.stderr else ""
        if process.wait() != 0:
            raise ValueError(f"xperf dumper failed: {errors[:300]}")
    result = analysis(frames, chain, {
        "etl": etl.name if etl.exists() else None,
        "xperf_dump": dump.name if dump else "streamed_without_intermediate_file",
        "pid": pid, "etw_start_utc": utc(start_us), "etw_end_utc": utc(end_us),
        "time_join": "QPC bracketed UTC estimate vs ETW UTC; no flight X alignment",
    }, lost, summary)
    if translation is not None:
        flight, threads = translation
        result["translation"] = join_translation(flight, capture / "frame_diagnose" / "frames.csv", frames, pid, threads)
    write(result, frames, output)
    return result


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("capture_dir", type=Path)
    parser.add_argument("--out", type=Path)
    parser.add_argument("--xperf-dump", type=Path,
                        help="Existing text from xperf -i trace.etl -a dumper")
    parser.add_argument("--etw-start-utc",
                        help="Precise trace UTC origin, required only if ETL is unavailable")
    parser.add_argument("--flight", type=Path, help="Retained flight JSON from the same capture")
    parser.add_argument("--translation-thread", action="append", help="Exact flight thread label; repeat for more threads")
    args = parser.parse_args(argv)
    if bool(args.flight) != bool(args.translation_thread):
        parser.error("--flight and --translation-thread must be used together")
    try:
        output = args.out or args.capture_dir / "cpu_chain_diagnose"
        translation = (args.flight, args.translation_thread) if args.flight else None
        result = run(args.capture_dir, output, args.xperf_dump, args.etw_start_utc, translation)
    except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError) as exc:
        parser.exit(2, f"cpu_chain_diagnose: {exc}\n")
    print(f"{result['decision']}; {result['etw_fully_covered_frames']} frames "
          f"covered by ETW; outputs: {output}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
