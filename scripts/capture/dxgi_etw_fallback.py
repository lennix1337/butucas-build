#!/usr/bin/env python3
"""DXGI Present *API* timing from an existing xperf dumper text file.

This is an offline fallback when PresentMon sees no display events. Timestamps
are xperf's trace-relative microseconds (QPC-derived), not display/scanout
timestamps. An ETW DXGI Present call may never be shown on the monitor.

Create the input outside the repository with an existing CpuGpu ETL:
  xperf -i cpu-hardfault.etl -a dumper -o dxgi-events.txt
No title, ETW recorder or PresentMon process is started by this script.
"""

import argparse
import json
import math
from pathlib import Path
import re
import sys


START = "Microsoft-Windows-DXGI/Present/win:Start,"
STOP = "Microsoft-Windows-DXGI/Present/win:Stop,"
PID = re.compile(r"^\s*(.*?)\s*\((\d+)\)\s*$")
CHAIN = re.compile(r"pIDXGISwapChain\s*:\s*(0x[0-9a-fA-F]+)")
RESULT = re.compile(r"Result\s*:\s*(-?\d+)")


class EvidenceError(ValueError):
    """Trace does not establish a valid DXGI Present API interval stream."""


def percentile(samples: list[float], q: float) -> float | None:
    if not samples:
        return None
    values = sorted(samples)
    return values[math.ceil(q * len(values)) - 1]


def summarize(samples: list[float]) -> dict:
    return {
        "count": len(samples),
        "p50_ms": percentile(samples, 0.50),
        "p95_ms": percentile(samples, 0.95),
        "p99_ms": percentile(samples, 0.99),
        "max_ms": max(samples) if samples else None,
    }


def event(line: str, prefix: str) -> tuple[int, str, int, int, str] | None:
    if not line.startswith(prefix):
        return None
    # xperf's dumper header has the same event name but "TimeStamp" instead
    # of a numeric time. Reject headers and malformed payloads explicitly.
    fields = line[len(prefix):].split(",", 4)
    if len(fields) != 5:
        raise EvidenceError("incomplete xperf DXGI event")
    try:
        stamp = int(fields[0])
        thread = int(fields[2])
    except ValueError:
        if fields[0].strip() == "TimeStamp":
            return None
        raise EvidenceError("invalid xperf timestamp or thread ID") from None
    match = PID.fullmatch(fields[1])
    if not match:
        raise EvidenceError("invalid xperf process identity")
    name, pid_text = match.groups()
    return stamp, name.strip(), int(pid_text), thread, fields[4]


def diagnose(path: Path, *, pid: int, swapchain: str | None = None) -> dict:
    if pid <= 0:
        raise EvidenceError("PID must be positive")
    # A numeric PID is not a stable process identity across an ETW session:
    # Windows can reuse it after one process exits. Fail closed rather than
    # silently join two applications' API presents under the same number.
    process_name: str | None = None
    pending: dict[tuple[int, int], tuple[int, str]] = {}
    starts: dict[str, list[int]] = {}
    durations: dict[str, list[float]] = {}
    unmatched = 0
    matched = 0
    failed = 0
    with path.open("r", encoding="utf-8-sig", errors="replace") as stream:
        for line in stream:
            start = event(line, START)
            if start is not None:
                stamp, name, process, thread, details = start
                if process != pid:
                    continue
                if process_name is None:
                    process_name = name.casefold()
                elif name.casefold() != process_name:
                    raise EvidenceError("PID reused across different process names; cannot join DXGI Present streams")
                chain = CHAIN.search(details)
                if chain is None:
                    raise EvidenceError("DXGI start missing swap-chain address")
                address = chain.group(1).casefold()
                key = process, thread
                if key in pending:
                    raise EvidenceError("nested/unmatched DXGI Present on one thread")
                pending[key] = stamp, address
                continue
            stop = event(line, STOP)
            if stop is None:
                continue
            stamp, name, process, thread, details = stop
            if process != pid:
                continue
            if process_name is None:
                process_name = name.casefold()
            elif name.casefold() != process_name:
                raise EvidenceError("PID reused across different process names; cannot join DXGI Present streams")
            begun = pending.pop((process, thread), None)
            if begun is None:
                unmatched += 1
                continue
            begin, address = begun
            if stamp < begin:
                raise EvidenceError("non-monotonic xperf DXGI timestamps")
            result = RESULT.search(details)
            if not result:
                raise EvidenceError("DXGI stop lacks HRESULT result")
            if int(result.group(1)) != 0:
                failed += 1
                continue
            starts.setdefault(address, []).append(begin)
            durations.setdefault(address, []).append((stamp - begin) / 1000)
            matched += 1
    if pending or unmatched or failed:
        raise EvidenceError(f"incomplete/failed DXGI call pairs: pending={len(pending)}, orphan_stops={unmatched}, failed={failed}")
    if not matched:
        raise EvidenceError(f"no completed DXGI Present API events for PID {pid}")
    if swapchain is not None:
        selected = swapchain.casefold()
        if selected not in starts:
            raise EvidenceError(f"swap-chain {swapchain} absent from DXGI trace for PID {pid}")
    elif len(starts) != 1:
        raise EvidenceError(f"{len(starts)} swap chains for PID {pid}; choose --swapchain")
    else:
        selected = next(iter(starts))
    stamps = starts[selected]
    if any(b <= a for a, b in zip(stamps, stamps[1:])):
        raise EvidenceError("non-increasing DXGI Present starts")
    intervals = [(b - a) / 1000 for a, b in zip(stamps, stamps[1:])]
    return {
        "source": "xperf Microsoft-Windows-DXGI/Present API start/stop events",
        "time_basis": "xperf trace-relative QPC-derived microseconds; no original absolute QPC counter or wall-clock anchor",
        "process_id": pid,
        "process_name": process_name,
        "swapchain": selected,
        "completed_present_calls": len(stamps),
        "trace_relative_first_us": stamps[0],
        "trace_relative_last_us": stamps[-1],
        "present_api_interval": summarize(intervals),
        "present_api_call_duration": summarize(durations[selected]),
        "qualified_display_p99_ms": None,
        "display_status": "UNMEASURED: no kernel display-change/scanout events or process-to-screen proof",
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("events", type=Path, help="previously exported xperf dumper text")
    parser.add_argument("--pid", type=int, required=True)
    parser.add_argument("--swapchain")
    parser.add_argument("--json", type=Path)
    args = parser.parse_args(argv)
    if args.json is not None and args.json.resolve().is_relative_to(Path(__file__).resolve().parents[2]):
        parser.error("JSON output must stay outside the source repository")
    try:
        result = diagnose(args.events, pid=args.pid, swapchain=args.swapchain)
    except (EvidenceError, OSError) as exc:
        parser.error(str(exc))
    if args.json:
        args.json.write_text(json.dumps(result, indent=2) + "\n", encoding="utf-8")
    timing = result["present_api_interval"]
    print(f"DXGI Present API: {timing['count']} intervals, p50/p95/p99 "
          f"{timing['p50_ms']}/{timing['p95_ms']}/{timing['p99_ms']} ms")
    print("Displayed-frame p95/p99: UNMEASURED (DXGI calls are not monitor presents)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
