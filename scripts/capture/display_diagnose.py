#!/usr/bin/env python3
"""Offline PresentMon 2.6 display-change intervals, independent of VIctory's FPS meter.

Use a previously captured PresentMon CSV; this never launches the title or
starts ETW. MsBetweenPresents counts DXGI present events, not rendered frames.
MsBetweenDisplayChange is a PresentMon display-change interval, not a raw
hardware scanout timestamp and not an slDLSSGGetState frame count.

Only a single process, swap chain and present mode is analyzed. A result is
qualified as focused independent-flip evidence only with an explicit operator
focus attestation, enough valid events, and sufficiently complete coverage.
It cannot attribute which display changes came from DLSS Frame Generation.
"""

import argparse
import csv
from datetime import datetime, timedelta
import json
import math
from pathlib import Path
import re
import sys


REQUIRED = {
    "Application", "ProcessID", "SwapChainAddress", "PresentMode",
    "TimeInDateTime", "MsBetweenPresents", "MsBetweenDisplayChange",
}
# PresentMon 2.x with --v2_metrics renames the same measurements: the wall
# stamp is CPUStartDateTime, the present-to-present interval is FrameTime and
# the time a frame stayed on screen (to the next display change) is
# DisplayedTime. The v1 names above are used when they are present.
REQUIRED_V2 = {
    "Application", "ProcessID", "SwapChainAddress", "PresentMode",
    "CPUStartDateTime", "FrameTime", "DisplayedTime",
}
V2_COLUMNS = {
    "TimeInDateTime": "CPUStartDateTime",
    "MsBetweenPresents": "FrameTime",
    "MsBetweenDisplayChange": "DisplayedTime",
}
STAMP = re.compile(
    r"^(\d{4})-(\d{1,2})-(\d{1,2})[ T](\d{1,2}):(\d{2}):(\d{2})(?:\.(\d+))?$"
)
MIN_EVENTS = 100
MIN_COVERAGE = 0.95


class EvidenceError(ValueError):
    """The input cannot support an unambiguous display comparison."""


def timestamp(value: str) -> datetime:
    """PresentMon uses local wall time and may print a one-digit month/day."""
    match = STAMP.fullmatch(value.strip())
    if match is None:
        raise EvidenceError(f"unsupported PresentMon TimeInDateTime: {value!r}")
    year, month, day, hour, minute, second = map(int, match.groups()[:6])
    micros = int((match.group(7) or "").ljust(6, "0")[:6])
    try:
        return datetime(year, month, day, hour, minute, second, micros)
    except ValueError as exc:
        raise EvidenceError(f"invalid PresentMon timestamp: {value!r}") from exc


def interval(value: str) -> float | None:
    """NA, zero, negative, nonfinite and malformed intervals are not samples."""
    try:
        number = float(value)
    except (ValueError, TypeError):
        return None
    return number if math.isfinite(number) and number > 0 else None


def percent(values: list[float], q: float) -> float | None:
    if not values:
        return None
    ordered = sorted(values)
    return ordered[max(0, math.ceil(len(ordered) * q) - 1)]


def statistics(values: list[float]) -> dict:
    order = sorted(values)
    def rank(q: float) -> float | None:
        return order[max(0, math.ceil(len(order) * q) - 1)] if order else None
    return {
        "count": len(values),
        "p50_ms": rank(0.50),
        "p95_ms": rank(0.95),
        "p99_ms": rank(0.99),
        "max_ms": max(values) if values else None,
        "above_16_667_ms": sum(v > 1000 / 60 for v in values),
        "above_33_333_ms": sum(v > 1000 / 30 for v in values),
    }


def capture_window(path: Path) -> tuple[datetime, datetime, tuple[int, int]]:
    """Use the runner's world measurement window, not guessed relative seconds.

    Both the runner and PresentMon use this Windows PC's clock. Convert Unix
    seconds to its local time before comparing PresentMon's local wall stamps.
    This does not eliminate wall-clock jumps or prove foreground focus.
    """
    pieces = path.read_text(encoding="utf-8").strip().split()
    if len(pieces) != 2:
        raise EvidenceError("capture window must contain exactly two Unix seconds")
    try:
        start_epoch, end_epoch = map(int, pieces)
        if start_epoch <= 0 or end_epoch <= start_epoch:
            raise ValueError("non-increasing capture window")
        return (datetime.fromtimestamp(start_epoch), datetime.fromtimestamp(end_epoch),
                (start_epoch, end_epoch))
    except (ValueError, OverflowError, OSError) as exc:
        raise EvidenceError("invalid capture window Unix timestamps") from exc


def diagnose(
    csv_path: Path,
    *,
    application: str = "victory.exe",
    pid: int | None = None,
    swapchain: str | None = None,
    skip_seconds: float = 0,
    duration_seconds: float | None = None,
    foreground_confirmed: bool = False,
    window_file: Path | None = None,
    collector_start_unix_ms: int | None = None,
    collector_stop_unix_ms: int | None = None,
) -> dict:
    """Analyze one contiguous PresentMon stream, never infer generated-frame timing."""
    if skip_seconds < 0 or not math.isfinite(skip_seconds):
        raise EvidenceError("skip_seconds must be nonnegative and finite")
    if duration_seconds is not None and (duration_seconds <= 0 or not math.isfinite(duration_seconds)):
        raise EvidenceError("duration_seconds must be positive and finite")
    if window_file is not None and (skip_seconds != 0 or duration_seconds is not None):
        raise EvidenceError("--window-file cannot be combined with relative skip/duration")

    if (collector_start_unix_ms is None) != (collector_stop_unix_ms is None):
        raise EvidenceError("both collector UTC start/stop anchors are required for clock calibration")
    rows = []
    with csv_path.open(newline="", encoding="utf-8-sig") as stream:
        reader = csv.DictReader(stream)
        names = set(reader.fieldnames or ())
        column = {k: k for k in V2_COLUMNS}
        required = REQUIRED
        if not REQUIRED <= names and REQUIRED_V2 <= names:
            column = dict(V2_COLUMNS)
            required = REQUIRED_V2
        missing = required - names
        if missing:
            raise EvidenceError("PresentMon CSV missing columns: " + ", ".join(sorted(missing)))
        for n, row in enumerate(reader, start=2):
            if row["Application"].casefold() != application.casefold():
                continue
            try:
                process = int(row["ProcessID"])
            except (TypeError, ValueError) as exc:
                raise EvidenceError(f"row {n}: invalid ProcessID") from exc
            if pid is not None and process != pid:
                continue
            if swapchain is not None and row["SwapChainAddress"].casefold() != swapchain.casefold():
                continue
            rows.append({
                "time": timestamp(row[column["TimeInDateTime"]]),
                "pid": process,
                "chain": row["SwapChainAddress"],
                "mode": row["PresentMode"],
                "host_ms": interval(row[column["MsBetweenPresents"]]),
                "display_ms": interval(row[column["MsBetweenDisplayChange"]]),
            })

    if not rows:
        raise EvidenceError(f"no records for {application}; check the application/PID and CSV")
    streams = {(r["pid"], r["chain"].casefold()) for r in rows}
    if len(streams) != 1:
        raise EvidenceError(
            f"{len(streams)} process/swap-chain streams; pass --pid and --swapchain "
            "(do not mix multiple swap chains or process restarts)"
        )
    # The CSV timestamps describe when a present was recorded, not when it
    # scanned out. Relative selection avoids UTC/local time conversion guesses.
    if any(b["time"] < a["time"] for a, b in zip(rows, rows[1:])):
        raise EvidenceError("PresentMon records are out of chronological order")
    # PresentMon 2.6 can print the CPU start stamp with the local UTC offset
    # applied twice. As in presentmon_api_diagnose.py, find it only from BOTH
    # capture-owned anchors (one unique 15-minute offset must fit the first
    # and last stamps); this shifts stamp alignment, never an interval.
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
            begin_lag = (rows[0]["time"] + shift - started).total_seconds()
            end_lag = (stopped - rows[-1]["time"] - shift).total_seconds()
            if -1 <= begin_lag <= 6 and -1 <= end_lag <= 6:
                offsets.append(minutes * 60)
        if len(offsets) != 1:
            raise EvidenceError(f"UNVERIFIED_CPU_PRESENT_CLOCK: {len(offsets)} matching offsets")
        clock_shift_seconds = offsets[0]
        if clock_shift_seconds:
            shift = timedelta(seconds=clock_shift_seconds)
            for r in rows:
                r["time"] += shift
    window_epoch = None
    if window_file is not None:
        start, end, window_epoch = capture_window(window_file)
    else:
        start = rows[0]["time"] + timedelta(seconds=skip_seconds)
        end = start + timedelta(seconds=duration_seconds) if duration_seconds is not None else None
    selected = [r for r in rows if r["time"] >= start and (end is None or r["time"] < end)]
    if len(selected) < 2:
        raise EvidenceError("fewer than two presents in selected measurement window")
    # Counting many rows in a short burst does not prove coverage of the
    # requested world window. The recorder may have stopped early with exit 0.
    window_coverage = None
    if end is not None and window_file is not None:
        window_coverage = min(1.0, (selected[-1]["time"] - selected[0]["time"]).total_seconds()
                              / (end - start).total_seconds())
    modes = {r["mode"] for r in selected}
    if len(modes) != 1:
        raise EvidenceError(
            "present mode changed in this window; restrict --skip-seconds/--duration-seconds "
            "to one mode (do not combine composed and independent flip)"
        )

    # PresentMon's first interval may begin outside the selected time window.
    # Discard it instead of accepting an unknown boundary as a measurement.
    body = selected[1:]
    host = [r["host_ms"] for r in body if r["host_ms"] is not None]
    display = [r["display_ms"] for r in body if r["display_ms"] is not None]
    coverage = len(display) / len(body)
    mode = selected[0]["mode"]
    independent = mode == "Hardware: Independent Flip"
    reasons = []
    if not independent:
        reasons.append(f"present mode {mode!r} is not confirmed independent flip")
    if not foreground_confirmed:
        reasons.append("foreground focus was not independently confirmed in the capture")
    if len(display) < MIN_EVENTS:
        reasons.append(f"only {len(display)} display-change samples (<{MIN_EVENTS})")
    if coverage < MIN_COVERAGE:
        reasons.append(f"only {coverage:.1%} of interval rows have display-change values (<{MIN_COVERAGE:.0%})")
    if window_coverage is not None and window_coverage < 0.90:
        reasons.append(f"recorder spans only {window_coverage:.1%} of the requested capture window (<90%)")

    eligible = not reasons
    display_stats = statistics(display)
    return {
        "schema_version": 1,
        "source": "PresentMon CSV (not SDK counts; not raw hardware scanout timestamps)",
        "selection": {
            "application": application,
            "pid": selected[0]["pid"],
            "swapchain": selected[0]["chain"],
            "present_mode": mode,
            "skip_seconds": skip_seconds,
            "duration_seconds": duration_seconds,
            "capture_window_epoch": window_epoch,
            "collector_clock_shift_seconds": clock_shift_seconds,
            "capture_window_coverage": window_coverage,
            "rows": len(selected),
            "boundary_row_discarded": 1,
            "focus_attested_by_operator": foreground_confirmed,
        },
        "host_dxgi_present_intervals": statistics(host),
        "display_change_intervals": display_stats,
        "display_change_coverage": coverage,
        "missing_display_change_intervals": len(body) - len(display),
        "qualified_display_p99_ms": display_stats["p99_ms"] if eligible else None,
        "qualification_reasons": reasons,
        "limitations": (
            "PresentMon display-change intervals do not identify generated frames. "
            "A checked foreground option is only operator attestation, not per-frame proof. "
            "Composed modes are affected by DWM, and this CSV does not prove raw scanout timestamps."
        ),
    }


def plan() -> str:
    """Describe a future protocol; never spawn PresentMon, WPR or a title."""
    return (
        "NO CAPTURE STARTED. For a separately authorized focused run:\n"
        "1. Use the exact saved picture settings; record effective runtime settings and title PID.\n"
        "2. Keep its window foreground throughout the measurement; record focus evidence.\n"
        "3. Capture PresentMon 2.6 CSV outside the repository, with process ID and swap chain.\n"
        "4. Optionally collect a short, elevated CpuGpu ETW trace using the existing\n"
        "   scripts/capture/cpu-hardfault.wprp (never cancel another WPR session).\n"
        "5. Check lost ETW events, mode transitions, captured timestamps and focus;\n"
        "   use this offline analyzer on the CSV; do not equate SDK counts to scanout.\n"
    )


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("csv_path", nargs="?", type=Path, help="previously captured PresentMon CSV")
    parser.add_argument("--plan", action="store_true", help="print future protocol only; execute nothing")
    parser.add_argument("--application", default="victory.exe")
    parser.add_argument("--pid", type=int)
    parser.add_argument("--swapchain")
    parser.add_argument("--skip-seconds", type=float, default=0)
    parser.add_argument("--duration-seconds", type=float)
    parser.add_argument("--window-file", type=Path,
                        help="capture.sh window file (start/end Unix seconds); exact world measurement interval")
    parser.add_argument("--collector-start-unix-ms", type=int)
    parser.add_argument("--collector-stop-unix-ms", type=int)
    parser.add_argument("--foreground-confirmed", action="store_true",
                        help="operator attestation for the whole window; not measured by CSV")
    parser.add_argument("--json", type=Path, help="write report outside the repository")
    args = parser.parse_args(argv)
    if args.plan:
        print(plan(), end="")
        return 0
    if args.csv_path is None:
        parser.error("CSV path is required unless --plan is used")
    if args.json is not None and args.json.resolve().is_relative_to(Path(__file__).resolve().parents[2]):
        parser.error("--json output must be outside the source repository")
    try:
        report = diagnose(
            args.csv_path,
            application=args.application, pid=args.pid, swapchain=args.swapchain,
            skip_seconds=args.skip_seconds, duration_seconds=args.duration_seconds,
            foreground_confirmed=args.foreground_confirmed,
            window_file=args.window_file,
            collector_start_unix_ms=args.collector_start_unix_ms,
            collector_stop_unix_ms=args.collector_stop_unix_ms,
        )
    except (EvidenceError, OSError, csv.Error) as exc:
        parser.error(str(exc))
    if args.json is not None:
        args.json.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    changes = report["display_change_intervals"]
    p99 = changes["p99_ms"]
    qualified = report["qualified_display_p99_ms"]
    print(
        f"PresentMon {report['selection']['present_mode']}: "
        f"{changes['count']} display-change intervals / "
        f"{report['selection']['rows'] - 1} candidate intervals "
        f"(coverage {report['display_change_coverage']:.1%})"
    )
    print(f"Display-change p50/p95/p99: {changes['p50_ms']} / {changes['p95_ms']} / {p99} ms")
    if qualified is None:
        print("Qualified focused independent-flip displayed p99: UNVERIFIED")
        for reason in report["qualification_reasons"]:
            print("  - " + reason)
    else:
        print(f"Qualified focused independent-flip display-change p99: {qualified} ms")
    print("No SDK/FG-generated-frame provenance or raw scanout timestamps are inferred.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
