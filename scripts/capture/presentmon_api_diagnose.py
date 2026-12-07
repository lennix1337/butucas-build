#!/usr/bin/env python3
"""Validate API-only PresentMon rows without claiming display or scanout timing.

PresentMon 2.6 with --no_track_display --no_track_gpu can record CPU/DXGI
presentation events even where the full display collector creates no CSV.
CPUStartDateTime is a QPC-derived CPU event time converted to local wall time;
FrameTime is the collector's frame interval, not a displayed frame interval.
"""

import argparse
import csv
from datetime import datetime, timedelta
import json
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
from display_diagnose import EvidenceError, capture_window, interval, statistics, timestamp


NEEDED = {"Application", "ProcessID", "SwapChainAddress", "CPUStartDateTime", "FrameTime"}


def diagnose(path: Path, *, pid: int, application: str = "victory.exe", window_file: Path | None = None,
             collector_start_unix_ms: int | None = None, collector_stop_unix_ms: int | None = None) -> dict:
    if pid <= 0:
        raise EvidenceError("expected positive process ID")
    if (collector_start_unix_ms is None) != (collector_stop_unix_ms is None):
        raise EvidenceError("both collector UTC start/stop anchors are required for clock calibration")
    rows = []
    with path.open(newline="", encoding="utf-8-sig") as stream:
        reader = csv.DictReader(stream)
        missing = NEEDED - set(reader.fieldnames or ())
        if missing:
            raise EvidenceError("API-only CSV missing columns: " + ", ".join(sorted(missing)))
        # Full-display columns must not masquerade as the API-only schema.
        if "MsBetweenDisplayChange" in (reader.fieldnames or []):
            raise EvidenceError("unexpected display schema; use display_diagnose.py")
        for line, row in enumerate(reader, 2):
            if row["Application"].casefold() != application.casefold():
                continue
            try:
                row_pid = int(row["ProcessID"])
            except (TypeError, ValueError) as exc:
                raise EvidenceError(f"row {line}: invalid PID") from exc
            if row_pid != pid:
                continue
            frame = interval(row["FrameTime"])
            if frame is None:
                raise EvidenceError(f"row {line}: invalid FrameTime")
            rows.append((timestamp(row["CPUStartDateTime"]), row["SwapChainAddress"].casefold(), frame))
    if len(rows) < 2:
        raise EvidenceError("fewer than two matched API present rows")
    chains = {r[1] for r in rows}
    if len(chains) != 1 or not next(iter(chains)):
        raise EvidenceError(f"{len(chains)} swap-chain streams for PID {pid}; cannot combine")
    if any(b[0] <= a[0] for a, b in zip(rows, rows[1:])):
        raise EvidenceError("non-increasing CPUStartDateTime or mixed streams")
    # Affected PresentMon 2.6 installations can print CPUStartDateTime with
    # an extra local UTC offset. Never guess that offset from the window alone:
    # use BOTH the capture-owned UTC start and stop anchors, and require one
    # unique 15-minute offset matching the collected stream's boundaries.
    # The original CSV is preserved; this changes timestamp *alignment* only,
    # never FrameTime, CPU/GPU meaning, or display qualification.
    clock_shift_seconds = 0
    if collector_start_unix_ms is not None:
        try:
            started = datetime.fromtimestamp(collector_start_unix_ms / 1000)
            stopped = datetime.fromtimestamp(collector_stop_unix_ms / 1000)
        except (ValueError, OverflowError, OSError) as exc:
            raise EvidenceError("invalid collector UTC anchors") from exc
        if stopped <= started or (stopped - started).total_seconds() > 3600:
            raise EvidenceError("invalid collector UTC anchor duration")
        offsets = []
        for minutes in range(-14 * 60, 14 * 60 + 1, 15):
            shift = timedelta(minutes=minutes)
            begin_lag = (rows[0][0] + shift - started).total_seconds()
            end_lag = (stopped - rows[-1][0] - shift).total_seconds()
            if -1 <= begin_lag <= 6 and -1 <= end_lag <= 6:
                offsets.append(minutes * 60)
        if len(offsets) != 1:
            raise EvidenceError(f"UNVERIFIED_CPU_PRESENT_CLOCK: {len(offsets)} matching offsets; no API window claimed")
        clock_shift_seconds = offsets[0]
        if clock_shift_seconds:
            shift = timedelta(seconds=clock_shift_seconds)
            rows = [(at + shift, chain, ms) for at, chain, ms in rows]
    bounds = None
    coverage = None
    if window_file is not None:
        start, end, bounds = capture_window(window_file)
        rows = [r for r in rows if start <= r[0] < end]
        if len(rows) < 2:
            raise EvidenceError("fewer than two API presents in requested capture window")
        coverage = (rows[-1][0] - rows[0][0]).total_seconds() / (end - start).total_seconds()
        if coverage < .90:
            raise EvidenceError(f"INCOMPLETE_API_WINDOW: {coverage:.1%} time coverage (<90%)")
    if len(rows) < 101:
        raise EvidenceError(f"INSUFFICIENT_API_EVENTS: {len(rows)} present rows (<101)")
    # The first FrameTime may measure an interval starting outside the window.
    frame_ms = [r[2] for r in rows[1:]]
    clock_ms = [(b[0] - a[0]).total_seconds() * 1000 for a, b in zip(rows, rows[1:])]
    return {
        "source": "PresentMon API-only CPU/DXGI events (--no_track_display --no_track_gpu)",
        "time_basis": "CPUStartDateTime: QPC-derived CPU event time; local UTC offset cross-checked against independent collector start/stop anchors when supplied; no raw event QPC ticks provided",
        "collector_clock_shift_seconds": clock_shift_seconds,
        "collector_clock_calibrated": collector_start_unix_ms is not None,
        "pid": pid,
        "application": application,
        "swapchain": rows[0][1],
        "rows": len(rows),
        "window_epoch": bounds,
        "window_time_coverage": coverage,
        "api_frame_time_ms": statistics(frame_ms),
        "cpu_present_start_intervals_ms": statistics(clock_ms),
        "qualified_display_p99_ms": None,
        "display_status": "UNMEASURED: --no_track_display suppresses display/scanout tracking",
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("csv_path", type=Path)
    parser.add_argument("--pid", type=int, required=True)
    parser.add_argument("--application", default="victory.exe")
    parser.add_argument("--window-file", type=Path)
    parser.add_argument("--collector-start-unix-ms", type=int)
    parser.add_argument("--collector-stop-unix-ms", type=int)
    parser.add_argument("--json", type=Path)
    args = parser.parse_args(argv)
    if args.json is not None and args.json.resolve().is_relative_to(Path(__file__).resolve().parents[2]):
        parser.error("JSON output must stay outside source tree")
    try:
        result = diagnose(args.csv_path, pid=args.pid, application=args.application,
                          window_file=args.window_file,
                          collector_start_unix_ms=args.collector_start_unix_ms,
                          collector_stop_unix_ms=args.collector_stop_unix_ms)
    except (EvidenceError, OSError, csv.Error) as exc:
        parser.error(str(exc))
    if args.json:
        args.json.write_text(json.dumps(result, indent=2) + "\n", encoding="utf-8")
    frame = result["api_frame_time_ms"]
    print(f"API-only: {result['rows']} events; frame p50/p95/p99 {frame['p50_ms']} / {frame['p95_ms']} / {frame['p99_ms']} ms")
    print(result["display_status"])
    return 0


if __name__ == "__main__":
    sys.exit(main())
