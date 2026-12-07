#!/usr/bin/env python3
"""Correlate kernel present-history handoffs in existing xperf dumper text.

Input is a private, previously exported text file, made with:
  xperf -i cpu-hardfault.etl -a dumper -provider {802EC45A-1E99-4B83-9920-87C98277BA9D} -add_fieldnames -o history.txt

The history Start/Stop timestamps describe a software path through DWM.
They are not evidence that a frame became visible on a monitor.
"""

import argparse
from dataclasses import dataclass
import json
import math
from pathlib import Path
import re
import sys


PREFIX = "Microsoft-Windows-DxgKrnl/"
DETAILED_START = PREFIX + "PresentHistoryDetailed/win:Start"
HISTORY_START = PREFIX + "PresentHistory/win:Start"
HISTORY_STOP = PREFIX + "PresentHistory/win:Stop"
QUEUE_START = PREFIX + "PresentQueuePacket/win:Start"
PRESENT_INFO = PREFIX + "Present/win:Info"
KINDS = (DETAILED_START, HISTORY_START, HISTORY_STOP, QUEUE_START, PRESENT_INFO)
HEADER = re.compile(r"^([^,]+),\s*(\d+),\s*(.*?)\s+\(\s*(\d+)\),\s*(\d+),\s*\d+,\s*(.*)$")
FIELD = re.compile(r'"([^"\r\n]+?)\s*:\s*([^"\r\n]+)"')


class EvidenceError(ValueError):
    """The trace does not support an unambiguous software history pairing."""


@dataclass(frozen=True)
class Event:
    kind: str
    stamp: int
    name: str
    pid: int
    tid: int
    fields: dict[str, str]

    def require(self, key: str) -> str:
        value = self.fields.get(key)
        if not value:
            raise EvidenceError(f"{self.kind} missing {key} at {self.stamp}")
        return value


def parse(line: str) -> Event | None:
    kind = line.split(",", 1)[0]
    if kind not in KINDS:
        return None
    if "TimeStamp" in line[:120]:
        return None  # xperf metadata before EndHeader is not an event
    match = HEADER.match(line)
    if match is None:
        raise EvidenceError(f"malformed xperf {kind}; export with -add_fieldnames")
    actual_kind, stamp, name, pid, tid, tail = match.groups()
    fields = {key.strip(): value.strip() for key, value in FIELD.findall(tail)}
    if not fields:
        raise EvidenceError("xperf fields unnamed; export with -add_fieldnames")
    return Event(actual_kind, int(stamp), name.strip().casefold(), int(pid), int(tid), fields)


def summarize(values: list[float]) -> dict:
    ordered = sorted(values)
    def pct(q: float) -> float:
        return round(ordered[math.ceil(q * len(ordered)) - 1], 3)
    return {
        "count": len(ordered),
        "p50_ms": pct(0.50),
        "p95_ms": pct(0.95),
        "p99_ms": pct(0.99),
        "max_ms": round(ordered[-1], 3),
    }


def diagnose(path: Path, *, pid: int, window: str | None = None) -> dict:
    if pid <= 0:
        raise EvidenceError("PID must be positive")
    if path.suffix.casefold() == ".etl":
        raise EvidenceError("input must be existing xperf dumper text, not an ETL")
    if path.resolve().is_relative_to(Path(__file__).resolve().parents[2]):
        raise EvidenceError("xperf input must stay outside the source repository")
    rows: list[Event] = []
    with path.open("r", encoding="utf-8-sig", errors="replace") as stream:
        for line in stream:
            item = parse(line)
            if item is not None:
                rows.append(item)
    if not rows:
        raise EvidenceError("no usable DxgKrnl present-history events")
    if any(a.stamp > b.stamp for a, b in zip(rows, rows[1:])):
        raise EvidenceError("events out of trace timestamp order")

    pending: dict[str, Event] = {}
    seen_tokens: set[str] = set()
    pairs: list[tuple[Event, Event]] = []
    orphan_boundary_stops = 0
    dwm_pid: int | None = None
    target_name: str | None = None
    target_starts: list[Event] = []
    for event in rows:
        if event.kind in (DETAILED_START, HISTORY_START):
            token = event.require("Token").casefold()
            if token in pending:
                raise EvidenceError("overlapping producer starts sharing a history token")
            seen_tokens.add(token)
            pending[token] = event
            if event.pid == pid:
                if event.kind != DETAILED_START:
                    raise EvidenceError("target present lacks detailed history start")
                if target_name is None:
                    target_name = event.name
                elif target_name != event.name:
                    raise EvidenceError("PID reused with a different process name")
                target_starts.append(event)
        elif event.kind == HISTORY_STOP:
            if event.name != "dwm.exe":
                raise EvidenceError("history stop not owned by DWM")
            if dwm_pid is None:
                dwm_pid = event.pid
            elif dwm_pid != event.pid:
                raise EvidenceError("multiple DWM PIDs in history trace")
            token = event.require("Token").casefold()
            start = pending.pop(token, None)
            if start is None:
                if token in seen_tokens:
                    raise EvidenceError("orphan history stop after token already active")
                orphan_boundary_stops += 1
                continue  # capture began after this token's producer event
            if event.stamp < start.stamp:
                raise EvidenceError("history stop predates producer start")
            if any(start.require(key).casefold() != event.require(key).casefold()
                   for key in ("Model", "TokenData", "Flags", "CustomDuration", "VmBusChannel")):
                raise EvidenceError("history token reused with conflicting payload")
            pairs.append((start, event))
    if not target_starts or target_name is None:
        raise EvidenceError(f"no detailed producer starts for PID {pid}")
    if any(event.pid == pid for event in pending.values()):
        raise EvidenceError("target producer start has no DWM history stop")
    matched = [(start, stop) for start, stop in pairs if start.pid == pid]
    if len(matched) != len(target_starts):
        raise EvidenceError("not all target producer starts have history stops")

    queues = [event for event in rows if event.kind == QUEUE_START and event.pid == pid]
    infos = [event for event in rows if event.kind == PRESENT_INFO and event.pid == pid]
    if len(queues) != len(target_starts) or len(infos) != len(target_starts):
        raise EvidenceError("producer/queue/window event counts differ")
    surfaces: set[tuple[str, str, str, str, str, str, str, str]] = set()
    seen_windows: set[int] = set()
    submit_sequences: set[str] = set()
    for start, queue, info in zip(target_starts, queues, infos):
        if any(event.name != target_name for event in (queue, info)):
            raise EvidenceError("target PID has inconsistent process names")
        if not (start.tid == queue.tid == info.tid and
                start.stamp <= queue.stamp <= info.stamp <= start.stamp + 100):
            raise EvidenceError("producer/queue/window correlation is ambiguous")
        if info.require("ReturnStatus") != "0":
            raise EvidenceError("failed kernel Present event")
        try:
            handle = int(info.require("hWindow"), 16)
            width = int(start.require("DestWidth"))
            height = int(start.require("DestHeight"))
        except ValueError as exc:
            raise EvidenceError("invalid window or surface dimensions") from exc
        if not handle or width <= 0 or height <= 0:
            raise EvidenceError("target present lacks a window/surface")
        seen_windows.add(handle)
        surfaces.add((str(handle), str(width), str(height), start.require("Model"),
                      start.require("TokenData"), start.require("Flags"),
                      queue.require("hContext"), info.require("hContext")))
        sequence = queue.require("SubmitSequence")
        if sequence in submit_sequences:
            raise EvidenceError("duplicate present queue submission sequence")
        submit_sequences.add(sequence)
    if len(surfaces) != 1 or len(seen_windows) != 1:
        raise EvidenceError("multiple target surfaces/contexts; cannot prove a single stream")
    target_window = next(iter(seen_windows))
    if window is not None:
        try:
            requested = int(window, 16)
        except ValueError as exc:
            raise EvidenceError("window handle must be hexadecimal") from exc
        if requested != target_window:
            raise EvidenceError("requested window does not match target present-history stream")
    _, width, height, model, _, flags, _, _ = next(iter(surfaces))
    elapsed = [(stop.stamp - start.stamp) / 1000 for start, stop in matched]
    return {
        "source": "xperf DxgKrnl PresentHistoryDetailed/Start -> DWM PresentHistory/Stop",
        "time_basis": "trace-relative QPC-derived microseconds",
        "process_id": pid,
        "process_name": target_name,
        "dwm_pid": dwm_pid,
        "window": hex(target_window),
        "surface_width": int(width),
        "surface_height": int(height),
        "history_model": model,
        "history_flags": flags,
        "paired_history_events": len(matched),
        "other_process_pairs": len(pairs) - len(matched),
        "boundary_orphan_stops_excluded": orphan_boundary_stops,
        "boundary_pending_other_processes_excluded": len(pending),
        "software_history_to_dwm_stop_ms": summarize(elapsed),
        "interpretation": "software present-history completion only; visible-frame timing unmeasured",
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("events", type=Path, help="existing private xperf dumper text (-add_fieldnames)")
    parser.add_argument("--pid", required=True, type=int, help="verified producer process PID")
    parser.add_argument("--window", help="optional expected hexadecimal window handle")
    parser.add_argument("--json", type=Path, help="save summary outside the source repository")
    args = parser.parse_args(argv)
    if args.json is not None and args.json.resolve().is_relative_to(Path(__file__).resolve().parents[2]):
        parser.error("JSON summary must stay outside the source repository")
    try:
        report = diagnose(args.events, pid=args.pid, window=args.window)
        if args.json is not None:
            args.json.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    except (EvidenceError, OSError) as exc:
        parser.error(str(exc))
    time = report["software_history_to_dwm_stop_ms"]
    print(f"Software PresentHistory Start -> DWM Stop: {time['count']} pairs; "
          f"p50={time['p50_ms']} p95={time['p95_ms']} p99={time['p99_ms']} max={time['max_ms']} ms")
    print(f"Producer PID={report['process_id']}, window={report['window']}, "
          f"surface={report['surface_width']}x{report['surface_height']}")
    print(report["interpretation"])
    return 0


if __name__ == "__main__":
    sys.exit(main())
