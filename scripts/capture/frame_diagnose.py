#!/usr/bin/env python3
"""Offline frame-interval diagnosis of a capture.sh directory.

Usage:
    python -B scripts/capture/frame_diagnose.py D:/VIctory-data/profile/<run>
    python -B scripts/capture/frame_diagnose.py <run> --out <outside-repo-dir>
    python -B scripts/capture/frame_diagnose.py <run> --paging-utc-offset=-03:00

Writes frames.csv, blocks.csv, summary.json and report.md. No game, profiler or
driver is opened. Old logs have durations in five-second batches, but no
individual frame timestamps. Optional `frame ends, qpc hz=...:` lines provide
raw tick counts per frame; QPC is NEVER converted to UTC without calibration.
All paging, WARN, PSO, phase and GPU observations retain their source scope.
"""

from __future__ import annotations

import argparse
import codecs
import csv
from datetime import datetime, timedelta, timezone
import io
import json
import math
from pathlib import Path
import re
import shutil
import statistics
import time
from typing import Any


LOG = re.compile(
    r"^(?P<when>\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(?:\.\d+)?)Z\s+"
    r"(?P<level>[A-Z]+)\s+\S+: (?P<message>.*)$"
)
ANSI = re.compile(r"\x1b\[[0-9;]*m")
GPU_TIME = re.compile(r"\ball\s+\d+\s+kinds together:\s*([\d.]+)\s*ms a frame\b")
GPU_MEMORY = re.compile(
    r"video memory as the system counts it, .*?: the card's own: budget (\d+) MB, in use (\d+) MB,"
    r".*?; the PC's shared with the card: budget (\d+) MB, in use (\d+) MB,"
)
HOST_MEMORY = re.compile(
    r"^memory: (\d+) MB private \((\d+) MB of it in memory; the PC has "
    r"(\d+) MB free and (\d+) MB left to commit\)"
)
# The last three counters are cumulative allocation traffic, not live bytes.
HOST_MEMORY_OPTIONAL = {
    "host_copy_span_mib": r"host copies of title memory: \d+ alive (\d+) MB",
    "snapshot_reserved_mib": r"snapshot buffers kept: \d+ reserving (\d+) MB",
    "texture_staging_live_mib": r"staging of textures: \d+ alive (\d+) MB",
    "host_texture_live_mib": r"host textures: \d+ alive (\d+) MB",
    "upload_created_total_mib": r"made so far: \d+ upload buffers (\d+) MB",
    "shared_created_total_mib": r"\d+ shared buffers (\d+) MB",
    "card_created_total_mib": r"\d+ card buffers (\d+) MB",
}
QPC = re.compile(r"^frame ends, qpc hz=(\d+):\s*(.*)$")
QPC_UTC_ANCHOR = re.compile(
    r"^frame qpc utc anchor:\s+unix_ns=(\d+)\s+qpc_lo=(\d+)\s+qpc_hi=(\d+)\s+hz=(\d+)$"
)
PHASE = re.compile(r"'(.+?)'\s+(\d+)\s+ms")
THRESHOLDS = (16.667, 40.0, 50.0, 100.0)

FRAME_COLUMNS = (
    "frame_index", "frame_ms", "block_id", "source_log_line",
    "block_log_at_utc", "previous_block_log_at_utc", "frame_at_utc",
    "qpc_end_tick", "qpc_frequency_hz", "qpc_delta_from_previous_in_block_ms", "qpc_interval_ms",
    "frame_at_utc_estimate", "utc_estimate_uncertainty_ms",
    "source_frame_ordinal_in_batch", "selection_method", "window_bracket_edge_ambiguous",
)
GAMEPLAY_COLUMNS = (
    "frame_index", "frame_ms", "qpc_start_tick", "qpc_end_tick", "qpc_frequency_hz",
    "frame_at_utc_estimate", "utc_estimate_uncertainty_ms", "selection_method",
    "window_bracket_edge_ambiguous", "coverage_complete",
)
BLOCK_COLUMNS = (
    "block_id", "source_log_line", "previous_block_log_at_utc", "block_log_at_utc",
    "frame_count", "qpc_source_log_line", "qpc_frequency_hz", "qpc_tick_count",
    "qpc_anchor_source_log_line", "qpc_anchor_bracket_ms",
    "source_frame_count", "selection_method",
    "p50_ms", "p95_ms", "p99_ms", "p99_9_ms",
    "over_16_667_ms", "over_40_ms", "over_50_ms", "over_100_ms",
    "paging_samples_in_log_anchor", "system_pages_input_avg_per_s",
    "system_pages_input_max_per_s", "system_available_ram_min_mib",
    "system_committed_max_gib", "warn_ids_emitted_in_log_anchor",
    "perf_warns_emitted_in_log_anchor", "gpu_timing_logged_nearby_ms_per_frame",
)


def utc_text(epoch: float | None) -> str:
    if epoch is None:
        return ""
    return datetime.fromtimestamp(epoch, timezone.utc).isoformat(timespec="milliseconds").replace("+00:00", "Z")


def utc_text_ns(ns: int) -> str:
    """Avoid loss of epoch precision from converting Unix nanoseconds to float."""
    whole_seconds, remainder = divmod(ns, 1_000_000_000)
    at = datetime.fromtimestamp(whole_seconds, timezone.utc) + timedelta(
        microseconds=remainder // 1000
    )
    return at.isoformat(timespec="microseconds").replace("+00:00", "Z")


def qpc_epoch_ns(tick: int, anchor: dict[str, int]) -> int:
    """QPC mid-bracket calibration; error from QPC bracketing is <= half width."""
    numerator = (2 * tick - anchor["qpc_lo"] - anchor["qpc_hi"]) * 1_000_000_000
    denominator = 2 * anchor["hz"]
    # Nearest integer ns, including for negative deltas (no floating epoch).
    delta = (
        (numerator + denominator // 2) // denominator
        if numerator >= 0 else -((-numerator + denominator // 2) // denominator)
    )
    return anchor["unix_ns"] + delta


def open_capture_text(path: Path, encoding: str = "utf-8", *, newline=None):
    """PowerShell 5.1 writes UTF-16 BOM; newer tools may write UTF-8 BOM."""
    raw = path.open("rb")
    try:
        prefix = raw.read(4)
        if prefix.startswith((codecs.BOM_UTF16_LE, codecs.BOM_UTF16_BE)):
            encoding = "utf-16"
        elif prefix.startswith(codecs.BOM_UTF8):
            encoding = "utf-8-sig"
        raw.seek(0)
        return io.TextIOWrapper(raw, encoding=encoding, errors="replace", newline=newline)
    except BaseException:
        raw.close()
        raise


def text_lines(path: Path, encoding: str):
    with open_capture_text(path, encoding) as stream:
        yield from stream


def sampled_gpu_memory(messages):
    """DXGI process-local segment samples, never an inferred continuous peak."""
    samples = [tuple(map(int, match.groups())) for message in messages
               if (match := GPU_MEMORY.search(message))]
    if not samples:
        return None
    def budget_percent(budget, usage):
        return max((100 * row[usage] / row[budget] for row in samples if row[budget]), default=None)
    return {
        "sample_count": len(samples),
        "local_peak_sampled_mib": max(row[1] for row in samples),
        "local_peak_sampled_budget_percent": budget_percent(0, 1),
        "shared_peak_sampled_mib": max(row[3] for row in samples),
        "shared_peak_sampled_budget_percent": budget_percent(2, 3),
    }


def sampled_host_memory(messages):
    """Summarize the existing copystat samples, preserving missing and cumulative fields."""
    fields = ("process_commit_mib", "process_working_set_mib",
              "physical_available_mib", "commit_headroom_mib")
    samples = []
    for message in messages:
        match = HOST_MEMORY.search(message)
        if not match:
            continue
        row = dict(zip(fields, map(int, match.groups())))
        for key, pattern in HOST_MEMORY_OPTIONAL.items():
            hit = re.search(pattern, message)
            row[key] = int(hit.group(1)) if hit else None
        # New logs carry independent OS success flags. In older logs an
        # all-zero pair is ambiguous; a single zero beside a nonzero is valid.
        for (first, second), flag in ((fields[:2], "process_memory_ok"),
                                      (fields[2:], "system_memory_ok")):
            validity = re.search(rf"\b{flag}=([01])\b", message)
            if (validity and validity.group(1) == "0") or (
                validity is None and row[first] == row[second] == 0
            ):
                row[first] = row[second] = None
        samples.append(row)
    if not samples:
        return None
    result = {"sample_count": len(samples), "coverage": {}}
    for key in (*fields, *HOST_MEMORY_OPTIONAL):
        values = [row[key] for row in samples if row[key] is not None]
        result["coverage"][key] = len(values)
        if key.endswith("created_total_mib"):
            result[key] = values[-1] if values else None
        elif key in fields[2:]:
            result[key.replace("_mib", "_min_sampled_mib")] = min(values, default=None)
        else:
            result[key.replace("_mib", "_peak_sampled_mib")] = max(values, default=None)
    return result


def ranked(values: list[float], quantile: float) -> float | None:
    """Match capture/report.py: sorted sample at floor(q * n), zero-indexed."""
    if not values:
        return None
    order = sorted(values)
    return order[min(len(order) - 1, int(quantile * len(order)))]


def stats(values: list[float]) -> dict[str, Any]:
    # All ranks use the same ordered sample. Keep the original input order
    # and the existing floor(q*n) convention; do not sort it four times.
    order = sorted(values)
    def rank(q: float) -> float | None:
        return order[min(len(order) - 1, int(q * len(order)))] if order else None
    return {
        "count": len(values),
        "interval_throughput_fps": 1000 * len(values) / math.fsum(values) if values else None,
        "p50_ms": rank(.5),
        "p95_ms": rank(.95),
        "p99_ms": rank(.99),
        "p99_9_ms": rank(.999),
        "max_ms": max(values) if values else None,
        "over_16_667_ms": sum(v > THRESHOLDS[0] for v in values),
        "over_40_ms": sum(v > THRESHOLDS[1] for v in values),
        "over_50_ms": sum(v > THRESHOLDS[2] for v in values),
        "over_100_ms": sum(v > THRESHOLDS[3] for v in values),
    }


def exact_qpc_interval(tick: int, previous: int | None, hz: int, rounded_ms: float) -> float | None:
    """An observed adjacent QPC delta, never infer an interval from a rounded log.

    The independent microsecond clock is printed to 0.1 ms; tolerate 0.1 ms
    for rounding and the two successive clock reads, otherwise reject the join.
    """
    if previous is None or tick <= previous or hz <= 0:
        return None
    duration = (tick - previous) * 1000 / hz
    return duration if abs(duration - rounded_ms) <= 0.1 else None


def optional_integer(message: str, pattern: str) -> int | None:
    hit = re.search(pattern, message)
    return int(hit.group(1)) if hit else None


def optional_float(message: str, pattern: str) -> float | None:
    hit = re.search(pattern, message)
    return float(hit.group(1)) if hit else None


def perf_warning(message: str, when: float, line: int) -> dict[str, Any]:
    """A folded WARN reports ONE worst five-second window, not the whole run."""
    windows = optional_integer(message, r"\bwindows=(\d+)")
    hit = re.search(r"\bcause=(.*?)\s+pipelines=\[", message)
    phases = re.search(r"\bphases=\[(.*?)\]", message)
    duration = optional_integer(message, r"\bfor=(\d+)s")
    return {
        "emitted_at_utc": utc_text(when),
        "source_log_line": line,
        "run_at_relative_s": optional_integer(message, r"\bat=(\d+)s"),
        "run_duration_s": duration,
        "run_windows": windows,
        "cause_reported": hit.group(1) if hit else None,
        "detail_scope": (
            "single_5s_window_not_individual_frames"
            if windows == 1 else "worst_p95_5s_window_somewhere_in_run"
        ),
        "worst_window": {
            "hard_faults_process": optional_integer(message, r"\bhard_faults=(\d+)"),
            "disk_pages_read_system": optional_integer(message, r"\bdisk_pages_read=(\d+)"),
            "available_ram_gib": optional_float(message, r"\bram_free=([\d.]+)GiB"),
            "commit_left_gib": optional_float(message, r"\bcommit_left=([\d.]+)GiB"),
            "system_commit_gib": optional_float(message, r"\bsystem_commit=([\d.]+)GiB"),
            "system_commit_limit_gib": optional_float(message, r"\bsystem_commit_limit=([\d.]+)GiB"),
            "process_commit_gib": optional_float(message, r"\bprocess_commit=([\d.]+)GiB"),
            "process_working_set_gib": optional_float(message, r"\bprocess_ws=([\d.]+)GiB"),
            "pso_wait_reported_ms": optional_integer(message, r"\bpipelines=\[waited\s+(\d+)\s+ms"),
            "phase_observations_ms": [
                {"name": name, "observed_ms_in_window": int(ms)}
                for name, ms in PHASE.findall(phases.group(1) if phases else "")
            ],
        },
    }


def read_metadata(directory: Path, issues: list[str]) -> dict[str, Any]:
    out: dict[str, Any] = {"window_epoch": None, "t0_epoch": None}
    for name, expected in (("window", 2), ("t0", 1)):
        path = directory / name
        if not path.is_file():
            if name == "window":
                issues.append("Missing window: all log frame batches will be selected.")
            continue
        try:
            with open_capture_text(path) as stream:
                values = [int(x) for x in stream.read().split()]
            if len(values) != expected or (name == "window" and values[0] >= values[1]):
                raise ValueError("invalid epoch count or ordering")
            out["window_epoch" if name == "window" else "t0_epoch"] = values if expected == 2 else values[0]
        except (OSError, ValueError) as exc:
            issues.append(f"Invalid {name}: {exc}; ignoring metadata.")
    memory = directory / "mem.txt"
    if memory.is_file():
        try:
            with open_capture_text(memory) as stream:
                parts = stream.read().split()
            if len(parts) % 2:
                raise ValueError("uneven key/value pairs")
            values = dict(zip(parts[::2], parts[1::2]))
            out["post_window_memory_snapshot_gib"] = {
                key: round(int(value) / (1 << 30), 4)
                for key, value in values.items() if key in {"ws", "commit", "private", "vram", "shared"}
            }
        except (OSError, ValueError) as exc:
            issues.append(f"Invalid mem.txt: {exc}.")
    return out


def read_log(directory: Path, window: list[int] | None, issues: list[str]) -> tuple[
    list[dict[str, Any]], list[dict[str, Any]], list[dict[str, Any]], list[tuple[float, float]],
    dict[str, Any] | None, dict[str, Any] | None
]:
    path = directory / "game.log"
    if not path.is_file():
        raise ValueError(f"Missing required game.log: {path}")
    blocks: list[dict[str, Any]] = []
    warnings: list[dict[str, Any]] = []
    perf_runs: list[dict[str, Any]] = []
    gpu_timing: list[tuple[float, float]] = []
    memory_messages: list[str] = []
    host_memory_messages: list[str] = []
    previous_block: float | None = None
    pending_qpc: dict[str, Any] | None = None
    pending_anchor: dict[str, Any] | None = None
    for line, raw in enumerate(text_lines(path, "utf-8-sig"), 1):
        hit = LOG.match(ANSI.sub("", raw.rstrip("\r\n")))
        if not hit:
            continue
        try:
            at = datetime.fromisoformat(hit.group("when") + "+00:00").timestamp()
        except ValueError:
            issues.append(f"Invalid UTC timestamp at game.log:{line}.")
            continue
        message = hit.group("message")
        selected = window is None or window[0] <= at < window[1]
        if message.startswith("frame times, ms: "):
            pending_qpc = None
            pending_anchor = None
            values = []
            for word in message[len("frame times, ms: "):].split():
                try:
                    value = float(word)
                    if not math.isfinite(value) or value <= 0:
                        raise ValueError("nonpositive or nonfinite duration")
                    values.append(value)
                except ValueError:
                    issues.append(f"Invalid frame interval at game.log:{line}: {word!r}, omitted.")
            if values:
                if previous_block is not None and previous_block > at:
                    issues.append(f"Backwards block log times at game.log:{line}; anchor unavailable.")
                block = {
                    "block_id": len(blocks) + 1,
                    "source_log_line": line,
                    "log_at": at,
                    "log_in_window": selected,
                    "previous_log_at": previous_block if previous_block is not None and previous_block < at else None,
                    "frames": values,
                }
                blocks.append(block)
                pending_qpc = block
            previous_block = at
        elif message.startswith("frame ends, qpc hz="):
            pending_anchor = None
            if pending_qpc is not None:
                original = pending_qpc
                if not (0 <= at - original["log_at"] < 1.0 and line - original["source_log_line"] <= 8):
                    issues.append(f"QPC at game.log:{line} too far from its frame batch; omitted.")
                else:
                    match = QPC.fullmatch(message)
                    tokens = match.group(2).split() if match else []
                    try:
                        hz = int(match.group(1)) if match else 0
                        ticks = [int(token) for token in tokens]
                        if hz <= 0:
                            raise ValueError("QPC frequency must be a positive integer")
                        if not ticks or len(ticks) != len(original["frames"]):
                            raise ValueError(f"expected {len(original['frames'])} ticks, got {len(ticks)}")
                        if any(tick < 0 or tick > 2**64 - 1 for tick in ticks) or any(
                            next_tick <= tick for tick, next_tick in zip(ticks, ticks[1:])
                        ):
                            raise ValueError("ticks must be valid increasing unsigned integers")
                        original["qpc_hz"] = hz
                        original["qpc_ticks"] = ticks
                        original["qpc_source_log_line"] = line
                        pending_anchor = original
                    except ValueError as exc:
                        issues.append(f"Invalid frame QPC at game.log:{line}: {exc}; tick batch omitted.")
            pending_qpc = None
        elif message.startswith("frame qpc utc anchor:"):
            if pending_anchor is not None:
                original = pending_anchor
                if not (
                    0 <= at - original["log_at"] < 2.0
                    and line - original["qpc_source_log_line"] <= 8
                ):
                    issues.append(f"QPC UTC anchor at game.log:{line} too far from QPC batch; omitted.")
                else:
                    match = QPC_UTC_ANCHOR.fullmatch(message)
                    try:
                        if match is None:
                            raise ValueError("unexpected anchor syntax")
                        unix_ns, qpc_lo, qpc_hi, hz = map(int, match.groups())
                        if not (0 <= unix_ns <= 2**128 - 1 and 0 <= qpc_lo <= qpc_hi <= 2**64 - 1):
                            raise ValueError("invalid unsigned bounds or reversed QPC bracket")
                        if not (0 < hz <= 2**64 - 1) or hz != original["qpc_hz"]:
                            raise ValueError("QPC frequency mismatch or zero")
                        if (qpc_hi - qpc_lo) * 500 > hz:
                            raise ValueError("QPC bracket wider than 2 ms")
                        if abs(unix_ns / 1_000_000_000 - at) > 120:
                            raise ValueError("anchor wall-clock time differs from log UTC by over 120 s")
                        original["qpc_utc_anchor"] = {
                            "unix_ns": unix_ns, "qpc_lo": qpc_lo, "qpc_hi": qpc_hi,
                            "hz": hz, "source_log_line": line,
                        }
                    except ValueError as exc:
                        issues.append(f"Invalid QPC UTC anchor at game.log:{line}: {exc}; omitted.")
            elif selected:
                issues.append(f"Unpaired QPC UTC anchor at game.log:{line}; omitted.")
            pending_anchor = None
        if selected:
            if "video memory as the system counts it," in message:
                memory_messages.append(message)
            if message.startswith("memory: "):
                host_memory_messages.append(message)
            if hit.group("level") in {"WARN", "ERROR"}:
                found = re.search(r'\bid="([^"]+)"', message)
                warning_id = found.group(1) if found else "unlabeled_" + hit.group("level").lower()
                warnings.append({"emitted_at": at, "id": warning_id, "source_log_line": line})
                if message.startswith("perf drop: "):
                    perf_runs.append(perf_warning(message, at, line))
            timing = GPU_TIME.search(message)
            if timing and "card" in message.lower():
                gpu_timing.append((at, float(timing.group(1))))
    if not blocks:
        raise ValueError("No usable 'frame times, ms:' batches in game.log; check VICTORY_FRAME_TIMES=1.")
    return (blocks, warnings, perf_runs, gpu_timing, sampled_gpu_memory(memory_messages),
            sampled_host_memory(host_memory_messages))


def read_paging(directory: Path, issues: list[str]) -> list[dict[str, Any]]:
    """Read raw PDH rows; timestamps remain naive until an offset is proved."""
    path = directory / "paging.csv"
    if not path.is_file():
        issues.append("Missing paging.csv: no system paging/available RAM association.")
        return []
    result: list[dict[str, Any]] = []
    with open_capture_text(path, newline="") as stream:
        header: dict[str, int] | None = None
        for line, fields in enumerate(csv.reader(stream), 1):
            if header is None:
                low = [s.lower() for s in fields]
                names = ("pages input/sec", "available mbytes", "committed bytes")
                if all(any(name in col for col in low) for name in names):
                    header = {name: next(i for i, col in enumerate(low) if name in col) for name in names}
                continue
            try:
                timestamp = fields[0].strip()
                values = [float(fields[header[name]]) for name in ("pages input/sec", "available mbytes", "committed bytes")]
                if not all(math.isfinite(v) and v >= 0 for v in values):
                    raise ValueError("nonfinite/negative counter")
                result.append({
                    "local_clock": timestamp,
                    "system_pages_input_per_s": values[0],
                    "system_available_mib": values[1],
                    "system_committed_gib": values[2] / (1 << 30),
                    "source_csv_row": line,
                    "at_utc_epoch": None,
                })
            except (ValueError, IndexError):
                issues.append(f"Unusable PDH row {line}; skipped.")
    if header is None:
        issues.append("paging.csv has no expected Memory counter header; paging unavailable.")
    elif not result:
        issues.append("paging.csv has no usable samples.")
    return result


def parse_offset(value: str) -> int:
    if value == "Z":
        return 0
    matched = re.fullmatch(r"([+-])(\d\d):(\d\d)", value)
    if not matched or int(matched.group(2)) > 14 or int(matched.group(3)) >= 60:
        raise argparse.ArgumentTypeError("expected UTC offset such as -03:00, +05:30 or Z")
    minutes = int(matched.group(2)) * 60 + int(matched.group(3))
    return minutes if matched.group(1) == "+" else -minutes


def local_epoch(clock: str, order: str, offset_minutes: int) -> float:
    fmt = "%m/%d/%Y" if order == "mdy" else "%d/%m/%Y"
    try:
        date = datetime.strptime(clock, fmt + " %H:%M:%S.%f")
    except ValueError:
        date = datetime.strptime(clock, fmt + " %H:%M:%S")
    return date.replace(tzinfo=timezone(timedelta(minutes=offset_minutes))).timestamp()


def align_paging(
    rows: list[dict[str, Any]],
    window: list[int] | None,
    explicit_offset: int | None,
    date_order: str,
    issues: list[str],
) -> dict[str, Any]:
    result: dict[str, Any] = {
        "source": "unavailable", "offset_minutes": None, "date_order": None,
        "sample_count": len(rows), "aligned_samples": 0,
        "scope": "system-wide counters sampled approximately once per second",
    }
    if not rows:
        return result
    if window is None and explicit_offset is None:
        result["source"] = "unaligned_missing_window_and_offset"
        issues.append("Typeperf has local clock only: supply --paging-utc-offset to align without a window.")
        return result
    options: list[tuple[int, float, str, int, list[float]]] = []
    orders = ("mdy", "dmy") if date_order == "auto" else (date_order,)
    offsets = (explicit_offset,) if explicit_offset is not None else range(-12 * 60, 14 * 60 + 1, 15)
    for order in orders:
        for offset in offsets:
            parsed: list[float] = []
            try:
                parsed = [local_epoch(r["local_clock"], order, offset) for r in rows]
            except ValueError:
                continue
            if window is None:
                score = len(parsed)
                first_delta = 0.0
            else:
                score = sum(window[0] - 2 <= at < window[1] + 2 for at in parsed)
                first_delta = abs(parsed[0] - window[0])
            options.append((score, first_delta, order, offset, parsed))
    if not options:
        issues.append("Cannot parse typeperf local dates; paging samples kept unaligned.")
        result["source"] = "unaligned_bad_date"
        return result
    options.sort(key=lambda item: (-item[0], item[1], item[2] != "mdy", abs(item[3])))
    count, first_delta, chosen_order, chosen_offset, parsed = options[0]
    if explicit_offset is None and (count < max(1, math.ceil(.8 * len(rows))) or first_delta > 15):
        issues.append("Typeperf UTC offset cannot be established from the measurement window; no temporal join.")
        result["source"] = "unaligned_ambiguous_timezone"
        return result
    if window is not None and count == 0:
        issues.append("Paging sample clocks do not overlap the measurement window; no temporal join.")
        result["source"] = "unaligned_no_overlap"
        return result
    for row, at in zip(rows, parsed):
        row["at_utc_epoch"] = at
    result.update({
        "source": "explicit_offset" if explicit_offset is not None else "inferred_from_window_first_sample",
        "offset_minutes": chosen_offset, "date_order": chosen_order,
        "aligned_samples": len(rows),
    })
    if date_order == "auto" and window is None:
        issues.append("Paging date order assumed MM/DD/YYYY without window; use --paging-date-order to override.")
    if explicit_offset is None:
        issues.append("Typeperf timezone inferred from window/first sample, not stored in paging.csv.")
    return result


def gpu_dmon(directory: Path, issues: list[str]) -> dict[str, Any] | None:
    path = directory / "gpu.txt"
    if not path.is_file():
        return None
    names = ("sm", "mem", "rxpci", "txpci")
    columns: dict[str, list[float]] = {name: [] for name in names}
    header: list[str] = []
    positions: dict[str, int] = {}
    count = 0
    header_count = 0
    layout_changes = 0
    skipped_rows = 0
    gpu_ids: set[int] = set()
    for line, raw in enumerate(text_lines(path, "utf-8"), 1):
        stripped = raw.strip()
        if not stripped:
            continue
        if stripped.startswith("#"):
            names_in_header = stripped[1:].split()
            if names_in_header and names_in_header[0].lower() == "gpu":
                new_header = [name.lower() for name in names_in_header]
                header_count += 1
                if header and new_header != header:
                    layout_changes += 1
                if len(new_header) != len(set(new_header)):
                    issues.append(f"Ambiguous duplicate GPU dmon columns at gpu.txt:{line}; skipping section.")
                    header, positions = [], {}
                else:
                    header = new_header
                    positions = {name: index for index, name in enumerate(header)}
            continue  # Also skip the repeating '# Idx W ...' unit row.
        if not header:
            continue
        fields = stripped.split()
        if len(fields) != len(header):
            skipped_rows += 1
            continue
        try:
            gpu_id = int(fields[positions["gpu"]])
            if gpu_id < 0:
                raise ValueError("negative GPU id")
        except (ValueError, KeyError):
            skipped_rows += 1
            continue
        # Repeated dmon headers identify new sections, not new runs. Do not reset
        # accumulators: a trailing idle sample must not replace active samples.
        count += 1
        gpu_ids.add(gpu_id)
        for name in names:
            index = positions.get(name)
            if index is None:
                continue
            try:
                value = float(fields[index])
            except ValueError:
                continue
            if math.isfinite(value) and value >= 0:
                columns[name].append(value)
    if not count:
        issues.append("gpu.txt has no usable dmon rows.")
        return None
    if skipped_rows:
        issues.append(f"Skipped {skipped_rows} malformed/mismatched dmon data rows in gpu.txt.")
    if len(gpu_ids) > 1:
        issues.append("gpu.txt covers multiple GPU IDs; dmon aggregates include every device, not just the title's GPU.")
    for name, values in columns.items():
        if len(values) != count:
            issues.append(
                f"GPU dmon {name} coverage {len(values)}/{count}; {name}_avg suppressed "
                "rather than reporting a subset as the whole run."
            )
    return {
        "samples": count, "scope": "unaligned run-level nvidia-smi dmon; NOT per-frame GPU time",
        "header_count": header_count, "layout_changes": layout_changes,
        "skipped_rows": skipped_rows, "gpu_ids": sorted(gpu_ids),
        **{f"{name}_samples": len(values) for name, values in columns.items()},
        **{
            f"{name}_avg": statistics.mean(values) if len(values) == count else None
            for name, values in columns.items()
        },
    }


def gameplay_qpc(directory: Path, blocks: list[dict[str, Any]], window: list[int] | None,
                 rows: list[dict[str, Any]] | None = None) -> dict[str, Any]:
    """Entire verified world interval, independent of the settled window.

    Include the interval crossing world entry (conservative), and all complete
    batches before inspection. Never substitute rounded durations for QPC.
    Historical captures lack explicit boundaries and cannot qualify.
    """
    reasons = []
    try:
        start, required_end, cutoff = (
            int((directory / name).read_text(encoding="utf-8-sig").strip())
            for name in ("gameplay-start-ns", "gameplay-required-end-ns", "gameplay-before-inspection-ns")
        )
        explicit = True
    except (OSError, ValueError):
        explicit = False
        reasons.append("explicit verified world/inspection boundaries missing")
        try:
            start = int((directory / "camera-start-unix").read_text().strip()) * 10**9
            required_end = cutoff = window[1] * 10**9 if window else 0
        except (OSError, ValueError):
            return {"complete": False, "issues": reasons, **stats([])}
    if not window or not 0 < start <= window[0] * 10**9 < window[1] * 10**9 <= required_end <= cutoff:
        return {"complete": False, "issues": reasons + ["invalid gameplay boundaries"], **stats([])}
    records = []
    unanchored = []
    preceding = None
    ordinal = 0
    for block in blocks:
        ticks, hz, anchor = block.get("qpc_ticks"), block.get("qpc_hz"), block.get("qpc_utc_anchor")
        if not ticks or not hz or len(ticks) != len(block["frames"]):
            ordinal += len(block["frames"])
            unanchored.append((ordinal, block.get("log_at")))
            preceding = None
            continue
        if not anchor:
            unanchored.append((ordinal + len(ticks), block.get("log_at")))
        for tick, duration in zip(ticks, block["frames"]):
            ordinal += 1
            previous = preceding
            preceding = (hz, tick)
            if not anchor:
                continue
            ns = qpc_epoch_ns(tick, anchor)
            uncertainty = (anchor["qpc_hi"] - anchor["qpc_lo"]) * 10**9 // (2 * hz)
            interval = exact_qpc_interval(tick, previous[1] if previous and previous[0] == hz else None, hz, duration)
            records.append((ordinal, ns, uncertainty, interval, hz, tick,
                            previous[1] if interval is not None and previous else None))
    # Retain the crossing interval at entry. Avoid inspection frames even
    # when the estimated UTC bracket touches the inspection boundary.
    chosen = [r for r in records if r[1] + r[2] >= start and r[1] + r[2] <= cutoff]
    if not chosen:
        return {"complete": False, "issues": reasons + ["no anchored gameplay intervals"], **stats([])}
    first, last = chosen[0], chosen[-1]
    before = next((r for r in reversed(records) if r[0] < first[0]), None)
    if not before or before[1] + before[2] >= start or before[0] + 1 != first[0]:
        reasons.append("world entry is not bracketed by consecutive anchored frames")
    if last[1] - last[2] < required_end:
        reasons.append("final QPC batch does not cover required gameplay end")
    if any(r[3] is None for r in chosen) or len(chosen) != last[0] - first[0] + 1:
        reasons.append("missing or invalid adjacent QPC intervals inside gameplay")
    if any(o > last[0] and (at is None or at * 10**9 <= cutoff) for o, at in unanchored):
        reasons.append("unanchored trailing gameplay batch before inspection")
    # Cross-batch UTC projection must agree with monotonic QPC. A clock jump
    # must not move an interval outside the gameplay selection unnoticed.
    for a, b in zip(([before] if before else []) + chosen, chosen if before else chosen[1:]):
        if a[4] != b[4] or b[5] <= a[5] or abs((b[1] - a[1]) - (b[5] - a[5]) * 10**9 / b[4]) > 5_000_000:
            reasons.append("QPC/UTC discontinuity in gameplay")
            break
    values = [r[3] for r in chosen if r[3] is not None]
    if len(values) < 100:
        reasons.append("insufficient gameplay intervals")
    complete = explicit and not reasons
    if rows is not None:
        for ordinal, ns, uncertainty, interval, hz, tick, previous_tick in chosen:
            rows.append({
                "frame_index": ordinal, "frame_ms": interval,
                "qpc_start_tick": previous_tick, "qpc_end_tick": tick,
                "qpc_frequency_hz": hz, "frame_at_utc_estimate": utc_text_ns(ns),
                "utc_estimate_uncertainty_ms": uncertainty / 1e6,
                "selection_method": "qpc_utc_estimate",
                "window_bracket_edge_ambiguous": ns - uncertainty < start <= ns + uncertainty,
                "coverage_complete": complete,
            })
    return {
        **stats(values), "complete": complete,
        "issues": reasons, "explicit_boundaries": explicit,
        "start_unix_ns": start, "required_end_unix_ns": required_end,
        "inspection_boundary_unix_ns": cutoff, "last_qpc_end_unix_ns": last[1],
        "unobserved_tail_to_inspection_ms": max(0, cutoff - last[1]) / 10**6,
        "required_end_gap_ms": max(0, required_end - last[1]) / 10**6,
        "scope": "verified world entry through last anchored frame before inspection; includes crossing entry interval",
    }


def analyze(directory: Path, paging_utc_offset: int | None = None, date_order: str = "auto") -> dict[str, Any]:
    """Pure read-only analysis. The returned dictionary can be rendered or tested."""
    issues: list[str] = []
    metadata = read_metadata(directory, issues)
    window = metadata["window_epoch"]
    blocks, warnings, runs, gpu_times, memory_samples, host_memory_samples = read_log(directory, window, issues)
    paging = read_paging(directory, issues)
    alignment = align_paging(paging, window, paging_utc_offset, date_order, issues)
    frames: list[dict[str, Any]] = []
    block_rows: list[dict[str, Any]] = []
    last_qpc: tuple[int, int] | None = None
    previous_batch_qpc: tuple[int, int] | None = None
    frame_selection_counts = {
        "qpc_utc_estimate": 0,
        "batch_emission_fallback": 0,
        "whole_log_no_window": 0,
        "excluded_qpc_estimate_outside_window": 0,
        "window_bracket_edge_ambiguous": 0,
        "selected_window_bracket_edge_ambiguous": 0,
    }
    for block in blocks:
        end, previous = block["log_at"], block["previous_log_at"]
        hz = block.get("qpc_hz")
        ticks = block.get("qpc_ticks")
        if ticks and last_qpc is not None and last_qpc[0] == hz and ticks[0] <= last_qpc[1]:
            issues.append(f"QPC not increasing across blocks at game.log:{block['source_log_line']}; omitted.")
            hz, ticks = None, None
        preceding = previous_batch_qpc
        previous_batch_qpc = (hz, ticks[-1]) if ticks else None
        if ticks:
            last_qpc = (hz, ticks[-1])
        anchor = block.get("qpc_utc_anchor") if ticks else None
        if anchor:
            # Parsing validates source fields; this final guard also protects
            # against timestamps out of datetime's supported range.
            try:
                utc_text_ns(qpc_epoch_ns(ticks[0], anchor))
                utc_text_ns(qpc_epoch_ns(ticks[-1], anchor))
            except (ValueError, OverflowError, OSError):
                issues.append(
                    f"QPC UTC estimates out of supported date range at "
                    f"game.log:{anchor['source_log_line']}; omitted."
                )
                anchor = None
        bracket_half_ms = (
            (anchor["qpc_hi"] - anchor["qpc_lo"]) * 500 / hz if anchor else None
        )
        bracket_half_ns = (
            (anchor["qpc_hi"] - anchor["qpc_lo"]) * 1_000_000_000 // (2 * hz)
            if anchor else 0
        )
        # All batches were parsed, including the one emitted just AFTER window
        # end. Select real QPC ends by bracketed UTC estimate, not log emission.
        # Old/unanchored batches cannot be split: preserve legacy batch rule.
        method = (
            "whole_log_no_window" if window is None else
            "qpc_utc_estimate" if anchor else "batch_emission_fallback"
        )
        selected_frames: list[tuple[int, float, int | None, bool]] = []
        for i, duration in enumerate(block["frames"]):
            ns = qpc_epoch_ns(ticks[i], anchor) if anchor else None
            ambiguous = bool(
                window is not None and ns is not None and (
                    abs(ns - window[0] * 1_000_000_000) <= bracket_half_ns
                    or abs(ns - window[1] * 1_000_000_000) <= bracket_half_ns
                )
            )
            if ambiguous:
                frame_selection_counts["window_bracket_edge_ambiguous"] += 1
            included = (
                window is None
                or (window[0] * 1_000_000_000 <= ns < window[1] * 1_000_000_000)
                if ns is not None
                else (window is None or block["log_in_window"])
            )
            if included:
                frame_selection_counts[method] += 1
                frame_selection_counts["selected_window_bracket_edge_ambiguous"] += int(ambiguous)
                selected_frames.append((i, duration, ns, ambiguous))
            elif ns is not None and window is not None:
                frame_selection_counts["excluded_qpc_estimate_outside_window"] += 1
        if not selected_frames:
            continue
        block_id = len(block_rows) + 1
        sample = [
            r for r in paging
            if previous is not None and r["at_utc_epoch"] is not None
            and previous < r["at_utc_epoch"] <= end
        ]
        nearby = [
            w for w in warnings if previous is not None and previous < w["emitted_at"] <= end
        ]
        nearby_gpu = [v for t, v in gpu_times if previous is not None and previous < t <= end]
        bs = stats([duration for _, duration, _, _ in selected_frames])
        block_rows.append({
            "block_id": block_id,
            "source_log_line": block["source_log_line"],
            "previous_block_log_at_utc": utc_text(previous),
            "block_log_at_utc": utc_text(end),
            "frame_count": bs["count"],
            "source_frame_count": len(block["frames"]),
            "selection_method": method,
            "qpc_source_log_line": block.get("qpc_source_log_line") if ticks else None,
            "qpc_frequency_hz": hz,
            "qpc_tick_count": len(selected_frames) if ticks else 0,
            "qpc_anchor_source_log_line": anchor["source_log_line"] if anchor else None,
            "qpc_anchor_bracket_ms": bracket_half_ms * 2 if anchor else None,
            "p50_ms": bs["p50_ms"], "p95_ms": bs["p95_ms"], "p99_ms": bs["p99_ms"],
            "p99_9_ms": bs["p99_9_ms"],
            "over_16_667_ms": bs["over_16_667_ms"],
            "over_40_ms": bs["over_40_ms"],
            "over_50_ms": bs["over_50_ms"], "over_100_ms": bs["over_100_ms"],
            "paging_samples_in_log_anchor": len(sample),
            "system_pages_input_avg_per_s": statistics.mean(r["system_pages_input_per_s"] for r in sample) if sample else None,
            "system_pages_input_max_per_s": max((r["system_pages_input_per_s"] for r in sample), default=None),
            "system_available_ram_min_mib": min((r["system_available_mib"] for r in sample), default=None),
            "system_committed_max_gib": max((r["system_committed_gib"] for r in sample), default=None),
            "warn_ids_emitted_in_log_anchor": ",".join(sorted(set(w["id"] for w in nearby))),
            "perf_warns_emitted_in_log_anchor": sum(w["id"] == "E-GPU-PERF-DROP" for w in nearby),
            "gpu_timing_logged_nearby_ms_per_frame": nearby_gpu[-1] if nearby_gpu else None,
        })
        for index, interval, projected_ns, ambiguous in selected_frames:
            frames.append({
                "frame_index": len(frames) + 1, "frame_ms": interval,
                "block_id": block_id, "source_log_line": block["source_log_line"],
                "block_log_at_utc": utc_text(end), "previous_block_log_at_utc": utc_text(previous),
                "frame_at_utc": "",  # Deliberately unavailable in VICTORY_FRAME_TIMES logs.
                "qpc_end_tick": ticks[index] if ticks else None,
                "qpc_frequency_hz": hz,
                "qpc_delta_from_previous_in_block_ms": (
                    1000 * (ticks[index] - ticks[index - 1]) / hz
                    if ticks and index > 0 else None
                ),
                "qpc_interval_ms": exact_qpc_interval(
                    ticks[index], ticks[index - 1] if index else (
                        preceding[1] if preceding and preceding[0] == hz else None
                    ), hz, interval
                ) if ticks else None,
                "frame_at_utc_estimate": (
                    utc_text_ns(projected_ns) if projected_ns is not None else ""
                ),
                "utc_estimate_uncertainty_ms": bracket_half_ms,
                "source_frame_ordinal_in_batch": index + 1,
                "selection_method": method,
                "window_bracket_edge_ambiguous": ambiguous,
            })
    if not frames:
        raise ValueError(
            "No frame intervals selected inside window; "
            "check window timestamps and VICTORY_FRAME_TIMES=1."
        )
    values = [r["frame_ms"] for r in frames]
    exact_intervals = [r["qpc_interval_ms"] for r in frames if r["qpc_interval_ms"] is not None]
    aligned_window_rows = [
        r for r in paging
        if r["at_utc_epoch"] is not None
        and (window is None or window[0] <= r["at_utc_epoch"] < window[1])
    ]
    system_rows = aligned_window_rows if alignment["aligned_samples"] else paging
    gameplay_rows: list[dict[str, Any]] = []
    summary = {
        "schema_version": 1, "capture": directory.name,
        "inputs": metadata, "selection": (
            "whole_log_no_window" if window is None else
            "per_frame_qpc_utc_estimate_if_valid_else_batch_emission"
        ),
        "frame_selection": {
            **frame_selection_counts,
            "source_batches_parsed": len(blocks),
            "selected_batches": len(block_rows),
            "scope": "QPC frames selected by estimated UTC in [start,end), "
                     "legacy or invalid QPC/UTC batch selected by log emission; "
                     "uncertainty counts include QPC bracket only, not wall-clock drift",
        },
        "frame_statistics": stats(values),
        "qpc_interval_statistics": {
            **stats(exact_intervals),
            "complete": len(exact_intervals) == len(frames),
            "scope": "adjacent QPC end deltas, checked against rounded interval; no fallback",
        },
        "gameplay_qpc": gameplay_qpc(directory, blocks, window, gameplay_rows),
        "block_count": len(block_rows),
        "qpc": {
            "blocks_with_valid_ticks": sum(b["qpc_tick_count"] > 0 for b in block_rows),
            "frames_with_valid_ticks": sum(b["qpc_tick_count"] for b in block_rows),
            "blocks_with_valid_utc_anchors": sum(
                b["qpc_anchor_source_log_line"] is not None for b in block_rows
            ),
            "frames_with_utc_estimate": sum(
                b["qpc_tick_count"] for b in block_rows
                if b["qpc_anchor_source_log_line"] is not None
            ),
            "utc_anchor": "per_block_bracketed_clock_sample" if any(
                b["qpc_anchor_source_log_line"] is not None for b in block_rows
            ) else None,
            "scope": "actual QueryPerformanceCounter ends; optional per-block UTC estimated "
                     "from bracketed SystemTime/QPC samples, never directly observed",
        },
        "paging_alignment": alignment,
        "system_paging": {
            "sample_count": len(system_rows),
            "scope": "system, sampled 1Hz; measurement-window subset if time-aligned",
            "pages_input_mean_per_s": statistics.mean(r["system_pages_input_per_s"] for r in system_rows) if system_rows else None,
            "pages_input_max_per_s": max((r["system_pages_input_per_s"] for r in system_rows), default=None),
            "available_ram_min_mib": min((r["system_available_mib"] for r in system_rows), default=None),
            "available_ram_mean_mib": statistics.mean(r["system_available_mib"] for r in system_rows) if system_rows else None,
            "committed_system_max_gib": max((r["system_committed_gib"] for r in system_rows), default=None),
        },
        "gpu_dmon": gpu_dmon(directory, issues),
        "gpu_memory_samples": memory_samples,
        "host_memory_samples": host_memory_samples,
        "warning_counts_by_id": {
            key: sum(w["id"] == key for w in warnings)
            for key in sorted(set(w["id"] for w in warnings))
        },
        "perf_warning_runs": runs,
        "timing_contract": {
            "frame_timestamp_utc": None,
            "frame_duration_source": "VICTORY_FRAME_TIMES=1 frame times, ms: batch",
            "frame_time_precision": "rounded to 0.1 ms in the log",
            "qpc": "optional real per-frame QPC end ticks, checked for count/order; "
                   "UTC estimated only when the same block contains a valid bracketed anchor",
            "utc_estimate_uncertainty_ms": "half the QPC bracket width only; "
                   "does not bound Windows wall-clock error, clock jumps, "
                   "uncalibrated drift or ETW clock synchronization",
            "block_anchor": "successive frame-time LOG timestamps; not precise frame boundaries",
            "window_filter": "when per-frame QPC has a valid bracketed UTC anchor, "
                             "select each frame by its estimated UTC in [start,end); "
                             "otherwise select the whole batch by LOG emission timestamp "
                             "(legacy fallback; edge batches may straddle window)",
            "paging_join": "system 1Hz samples in successive log timestamp anchors, never per-frame",
            "warn_join": "WARN emitted-in-anchor only; WARN run details from a single worst five-second window",
            "pso_and_phase": "WARN worst-window aggregates; no per-frame PSO/list attribution",
            "gpu": "GPU dmon has no time axis; list timing, if emitted nearby, is an aggregate, not per-frame GPU busy",
        },
        "limitations": list(dict.fromkeys(issues + [
            "No direct per-frame classification as RAM, lists, PSO or GPU is possible from these inputs.",
            "QPC->UTC window membership is based on a bracketed wall-clock estimate; "
            "Windows clock errors and drift are NOT bounded by the QPC bracket.",
            "System Pages Input/sec includes other processes and file cache activity; it is not the process hard-fault counter.",
            "WARN hard_faults are process hard faults for one worst window, not individual frame faults.",
            "mem.txt is a post-window snapshot; working set, private, commit, BAR/shared and VRAM are not additive.",
            "An ETW trace with timestamped faults, stacks, DXGI Presents and GPU timing is needed for causal attribution.",
        ])),
    }
    return {"frames": frames, "blocks": block_rows, "gameplay_frames": gameplay_rows, "summary": summary}


def report(analysis: dict[str, Any]) -> str:
    summary = analysis["summary"]
    s = summary["frame_statistics"]
    paging = summary["system_paging"]
    alignment = summary["paging_alignment"]
    fmt = lambda value: "unavailable" if value is None else f"{value:.1f}"
    full = summary.get("gameplay_qpc", {})
    lines = [
        f"# Offline frame diagnosis: {summary['capture']}",
        "",
        f"{s['count']} frame intervals in {summary['block_count']} logged batches. "
        f"p50 {fmt(s['p50_ms'])} ms; p95 {fmt(s['p95_ms'])} ms; "
        f"p99 {fmt(s['p99_ms'])} ms; p99.9 {fmt(s['p99_9_ms'])} ms; max {fmt(s['max_ms'])} ms.",
        f"Interval throughput {fmt(s.get('interval_throughput_fps'))} fps (all selected durations, including hitches; not displayed FPS).",
        f"Over 16.667 ms: {s['over_16_667_ms']}; over 40 ms: {s['over_40_ms']}; "
        f"over 50 ms: {s['over_50_ms']}; "
        f"over 100 ms: {s['over_100_ms']}. (Strictly greater.)",
        f"Real QPC ticks: {summary['qpc']['frames_with_valid_ticks']} frames in "
        f"{summary['qpc']['blocks_with_valid_ticks']} blocks; "
        f"UTC estimates in {summary['qpc']['frames_with_utc_estimate']} frames from "
        f"{summary['qpc']['blocks_with_valid_utc_anchors']} bracketed anchors.",
        f"Window selection: {summary['frame_selection']['qpc_utc_estimate']} individual "
        f"QPC-UTC estimates; {summary['frame_selection']['batch_emission_fallback']} "
        f"legacy batch-emission fallback frames; "
        f"{summary['frame_selection']['excluded_qpc_estimate_outside_window']} "
        f"QPC frames excluded outside window. "
        f"Brackets touching edge: {summary['frame_selection']['window_bracket_edge_ambiguous']} "
        f"(selected {summary['frame_selection']['selected_window_bracket_edge_ambiguous']}).",
        "",
        "## Whole gameplay QPC (including settle)",
        "",
        f"Coverage: {'complete' if full.get('complete') else 'not qualified'}. "
        f"Intervals: {full.get('count', 0)}; p95 {fmt(full.get('p95_ms'))} ms; "
        f"p99 {fmt(full.get('p99_ms'))} ms; max {fmt(full.get('max_ms'))} ms; "
        f">50 ms: {full.get('over_50_ms', 0)}.",
        f"Unobserved tail to inspection: {fmt(full.get('unobserved_tail_to_inspection_ms'))} ms.",
        "Coverage issues: " + ("; ".join(full.get("issues", [])) or "none"),
        "",
        "## Temporal evidence",
        "",
        "**Old frame logs contain no individual timestamps.** frames.csv leaves "
        "frame_at_utc blank even when QPC ticks are present; valid bracketed "
        "anchors add a separate frame_at_utc_estimate only. Its numeric uncertainty "
        "covers half the QPC bracket, NOT unknown Windows wall-clock error or drift. "
        "Every row retains a block_id and source log line for the original batch. "
        "Frames in valid QPC batches are selected by their UTC estimate; without a "
        "valid anchor the entire batch is selected by emission timestamp. "
        "blocks.csv joins system 1 Hz paging only between consecutive *log* timestamps; "
        "this is a coarse association, not a cause or a frame-specific measurement.",
        f"Paging alignment: {alignment['source']}; offset minutes {alignment['offset_minutes']}; "
        f"date order {alignment['date_order']}. "
        f"System pages input average {fmt(paging['pages_input_mean_per_s'])}/s, "
        f"maximum {fmt(paging['pages_input_max_per_s'])}/s, "
        f"minimum available RAM {fmt(paging['available_ram_min_mib'])} MiB.",
        "",
        "## Slowest batches by p99 (log timestamp, not frame time)",
        "",
        "| Log timestamp (UTC) | n | p99 ms | >40 ms | System pages in/s (block average) |",
        "|---|---:|---:|---:|---:|",
    ]
    for block in sorted(analysis["blocks"], key=lambda b: b["p99_ms"], reverse=True)[:8]:
        lines.append(
            f"| {block['block_log_at_utc']} | {block['frame_count']} | {fmt(block['p99_ms'])} "
            f"| {block['over_40_ms']} | {fmt(block['system_pages_input_avg_per_s'])} |"
        )
    lines.extend(["", "## Process faults, PSO waits and list phases", ""])
    if not summary["perf_warning_runs"]:
        lines.append("No E-GPU-PERF-DROP windows reported during the selected window.")
    for item in summary["perf_warning_runs"]:
        detail = item["worst_window"]
        names = ", ".join(
            f"{phase['name']} {phase['observed_ms_in_window']} ms"
            for phase in detail["phase_observations_ms"]
        ) or "unavailable"
        lines.append(
            f"- Emitted {item['emitted_at_utc']}; run at +{item['run_at_relative_s']} s "
            f"for {item['run_duration_s']} s ({item['run_windows']} windows); "
            f"reported cause {item['cause_reported'] or 'unknown'}; "
            f"worst-window process hard faults {detail['hard_faults_process']}; "
            f"PSO wait {detail['pso_wait_reported_ms']} ms; list/thread phases: {names}; "
            f"detail scope: {item['detail_scope']}."
        )
    lines.extend(["", "## GPU and memory", ""])
    gpu = summary["gpu_dmon"]
    if gpu is None:
        lines.append("No GPU dmon observations.")
    else:
        lines.append(
            f"nvidia-smi dmon ({gpu['samples']} untimestamped samples): "
            f"average SM utilization {fmt(gpu['sm_avg'])}%, "
            f"PCIe RX {fmt(gpu['rxpci_avg'])} MB/s, TX {fmt(gpu['txpci_avg'])} MB/s. "
            "These are not per-frame GPU busy measurements."
        )
    memory = summary["inputs"].get("post_window_memory_snapshot_gib", {})
    samples = summary.get("gpu_memory_samples")
    if samples:
        lines.append(
            f"DXGI sampled memory maxima ({samples['sample_count']} observations): "
            f"local {samples['local_peak_sampled_mib']} MiB, "
            f"shared {samples['shared_peak_sampled_mib']} MiB; "
            f"maximum same-sample budget usage {fmt(samples['local_peak_sampled_budget_percent'])}% / "
            f"{fmt(samples['shared_peak_sampled_budget_percent'])}%. Not a continuous peak."
        )
    else:
        lines.append("No DXGI segment-memory samples in the selected log scope; peak unavailable.")
    host_samples = summary.get("host_memory_samples")
    if host_samples:
        lines.append(
            f"Host memory log samples ({host_samples['sample_count']} observations, MiB): "
            f"process commit peak {fmt(host_samples['process_commit_peak_sampled_mib'])}, "
            f"process working set peak {fmt(host_samples['process_working_set_peak_sampled_mib'])}, "
            f"physical available minimum {fmt(host_samples['physical_available_min_sampled_mib'])}, "
            f"commit headroom minimum {fmt(host_samples['commit_headroom_min_sampled_mib'])}. "
            "Sampled extrema, not continuous peaks; ownership counters are not additive."
        )
    else:
        lines.append("No host memory log samples in the selected log scope; peak unavailable.")
    if memory:
        lines.append(
            "Post-window snapshot (GiB): "
            + ", ".join(f"{k}={v:.2f}" for k, v in memory.items())
            + ". The values must not be added together."
        )
    lines.extend(["", "## Limitations", ""])
    lines.extend(f"- {note}" for note in summary["limitations"])
    return "\n".join(lines) + "\n"


def write_outputs(analysis: dict[str, Any], directory: Path) -> None:
    repository = Path(__file__).resolve().parents[2]
    if directory.resolve().is_relative_to(repository):
        raise ValueError(f"Output must be outside repository (asset policy): {directory}")
    directory.mkdir(parents=True, exist_ok=True)
    for filename, key, fields in (
        ("frames.csv", "frames", FRAME_COLUMNS), ("blocks.csv", "blocks", BLOCK_COLUMNS),
        ("gameplay_frames.csv", "gameplay_frames", GAMEPLAY_COLUMNS),
    ):
        with (directory / filename).open("w", newline="", encoding="utf-8") as stream:
            writer = csv.DictWriter(stream, fields)
            writer.writeheader()
            writer.writerows(analysis.get(key, []))
    (directory / "summary.json").write_text(
        json.dumps(analysis["summary"], indent=2, ensure_ascii=False) + "\n", encoding="utf-8"
    )
    (directory / "report.md").write_text(report(analysis), encoding="utf-8")


def collect_flights(
    capture_dir: Path, runner_dir: Path, game_pid: int, run_start_unix: int
) -> dict[str, Any]:
    """Copy complete flight JSONs from a verified runner PID after the run exits.

    The caller must verify game_pid against the runner executable path during
    this run. A PID alone is not an identity across runs, so stale files are
    also rejected by their last-modified time.
    """
    repo = Path(__file__).resolve().parents[2]
    capture = capture_dir.resolve()
    runner = runner_dir.resolve()
    if capture.is_relative_to(repo) or runner.is_relative_to(repo):
        raise ValueError("flight directories must be outside the repository")
    if game_pid <= 0 or run_start_unix <= 0:
        raise ValueError("flight collection requires a verified positive PID and run start")
    if not capture.is_dir():
        raise ValueError(f"capture directory does not exist: {capture}")
    result: dict[str, Any] = {
        "pid": game_pid, "run_start_unix": run_start_unix,
        "source": str(runner), "destination": str(capture),
        "copied": [], "already_present": [], "skipped_old": [],
        "skipped_invalid_or_large": [], "skipped_conflict": [], "errors": [],
    }
    if capture == runner:
        result["note"] = "runner is capture; flight dumps already reside here"
        return result
    if not runner.is_dir():
        result["errors"].append("runner directory missing; no files copied")
        return result
    # flight.rs uses flight-<pid>-<reason>-<sequence>.json for play-<pid> logs, and
    # flight-<pid>-whole-<n>.bin for the record written whole (VICTORY_FLIGHT_NAMES),
    # a stream that may end in the middle of a record and has no size to hold it to.
    pattern = re.compile(rf"flight-{game_pid}-(?:[A-Za-z0-9_-]+-\d+\.json|whole-\d+\.bin)\Z")
    now = time.time()
    for source in sorted(runner.iterdir()):
        if not pattern.fullmatch(source.name) or source.is_symlink() or not source.is_file():
            continue
        try:
            info = source.stat()
            if info.st_mtime < run_start_unix - 3 or info.st_mtime > now + 120:
                result["skipped_old"].append(source.name)
                continue
            # A killed game can leave an asynchronous JSON dump incomplete.
            # Validate it only after the source process has exited.
            whole = source.suffix == ".bin"
            if info.st_size == 0 or (not whole and info.st_size > 256 * 1024 * 1024):
                result["skipped_invalid_or_large"].append(source.name)
                continue
            if not whole:
                try:
                    with source.open(encoding="utf-8") as stream:
                        trace = json.load(stream)
                except (ValueError, UnicodeError):
                    result["skipped_invalid_or_large"].append(source.name)
                    continue
                if not isinstance(trace, dict) or not isinstance(trace.get("traceEvents"), list):
                    result["skipped_invalid_or_large"].append(source.name)
                    continue
            target = capture / source.name
            if target.exists():
                if target.is_file() and target.stat().st_size == info.st_size:
                    result["already_present"].append(source.name)
                else:
                    result["skipped_conflict"].append(source.name)
                continue
            # Exclusive creation prevents overwriting archived dumps. If the
            # copy fails, remove ONLY a file created by this attempt.
            created = False
            try:
                with target.open("xb") as output_file:
                    created = True
                    with source.open("rb") as input_file:
                        shutil.copyfileobj(input_file, output_file, length=1 << 20)
            except OSError:
                if created:
                    target.unlink(missing_ok=True)
                raise
            result["copied"].append(source.name)
        except OSError as exc:
            result["errors"].append(f"{source.name}: {type(exc).__name__}: {exc}")
    return result


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("capture_dir", type=Path, help="Existing capture.sh folder (game.log is required)")
    parser.add_argument("--out", type=Path, help="Output directory outside repository; default <capture_dir>/frame_diagnose")
    parser.add_argument(
        "--paging-utc-offset", type=parse_offset, metavar="UTC_OFFSET",
        help="Explicit local Typeperf clock offset, e.g. --paging-utc-offset=-03:00; "
             "otherwise inferred from window if possible",
    )
    parser.add_argument(
        "--paging-date-order", choices=("auto", "mdy", "dmy"), default="auto",
        help="Typeperf date format; auto picks by overlap with window, otherwise assumes mdy",
    )
    parser.add_argument(
        "--copy-flight-only", action="store_true",
        help="After the game exits, copy PID-verified flight JSONs only; skip frame analysis",
    )
    parser.add_argument("--runner-dir", type=Path, help="Runner containing flight-<PID>-*.json")
    parser.add_argument("--game-pid", type=int, help="Exact game PID verified against runner exe")
    parser.add_argument("--run-start-unix", type=int, help="Unix seconds at process launch")
    arguments = parser.parse_args(argv)
    try:
        if arguments.copy_flight_only:
            if (arguments.runner_dir is None or arguments.game_pid is None
                    or arguments.run_start_unix is None):
                raise ValueError(
                    "--copy-flight-only requires --runner-dir, --game-pid and --run-start-unix"
                )
            print(json.dumps(
                collect_flights(
                    arguments.capture_dir, arguments.runner_dir,
                    arguments.game_pid, arguments.run_start_unix,
                ),
                indent=2, ensure_ascii=False,
            ))
            return 0
        analysis = analyze(arguments.capture_dir, arguments.paging_utc_offset, arguments.paging_date_order)
        output = arguments.out or arguments.capture_dir / "frame_diagnose"
        write_outputs(analysis, output)
    except (OSError, ValueError) as exc:
        parser.exit(2, f"frame_diagnose: {exc}\n")
    s = analysis["summary"]["frame_statistics"]
    print(
        f"{s['count']} intervals; p99={s['p99_ms']:.1f} ms, p99.9={s['p99_9_ms']:.1f} ms; "
        f"outputs: {output}"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
