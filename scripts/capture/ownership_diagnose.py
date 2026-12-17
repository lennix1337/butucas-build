#!/usr/bin/env python3
"""Join ownership-observer candidates to existing same-process diagnostic logs.

Address overlap is NOT object identity or proof of GPU ownership. In particular,
periodic copy totals are neither exact changed intervals nor attributable bytes.
Use one complete game.log per process; never join addresses across captures.
"""
from __future__ import annotations

import argparse
from collections import Counter
from dataclasses import dataclass, field
from datetime import datetime
import json
from pathlib import Path
import re

FIELD = re.compile(r'\b([a-z_]+)=("(?:[^"\\]|\\.)*"|Some\(\d+\)|None|[^\s]+)')
HEX = r'0x[0-9a-fA-F]+'
LAND = re.compile(rf'copy ({HEX})\+({HEX}) (.*?): fetched ([\d.]+) MB, put ([\d.]+) MB; .*?touch faults ([\d.]+) reads ([\d.]+) writes')
MEM = re.compile(rf'({HEX})\+(\d+) MB (.*?): (?:recorded CPU reads|read) by \[([^\]]*)\]')
WALL = re.compile(rf'({HEX})\+({HEX}): (\d+) pieces, (\d+) fetched, (\d+) written')
MAX_ADDRESS = 1 << 64


def fields(line):
    return dict(FIELD.findall(line))


def integer(value):
    if value is None:
        raise ValueError("missing integer")
    result = int(value, 16 if value.lower().startswith("0x") else 10)
    if not 0 <= result < MAX_ADDRESS:
        raise ValueError("integer out of range")
    return result


def interval(address, size):
    return (address, address + size) if address > 0 and size > 0 and address + size <= MAX_ADDRESS else None


def overlap(a, b):
    return max(0, min(a[1], b[1]) - max(a[0], b[0])) if a and b else 0


def union_bytes(spans):
    result = 0
    end = 0
    for start, stop in sorted(spans):
        result += max(0, stop - max(start, end))
        end = max(end, stop)
    return result


@dataclass
class Candidate:
    object: int
    generation: int
    address: int
    size: int
    resource: int
    bind: int
    memory: int
    start: int
    end: int | None = None
    end_reason: str | None = None
    locks: int = 0
    raw_modes: Counter = field(default_factory=Counter)
    lock_spans: list = field(default_factory=list)
    uncertainty: set = field(default_factory=set)

    @property
    def span(self):
        return interval(self.address, self.size)


def analyze(lines):
    issues = Counter()
    generations = {}
    live = {}
    locks = {}
    evidence = []
    seq = 0
    armed = False
    arms = 0
    incomplete = False
    previous_land = None
    land_window = None
    land_count = land_rows = 0
    prior_time = None
    binary_headers = 0
    source_rows = Counter()

    def finish_land():
        if land_count > land_rows:
            issues["land_census_unlisted_copies"] += land_count - land_rows
        if land_rows != min(land_count, 12):
            issues["land_census_missing_or_extra_rows"] += 1

    for line_no, line in enumerate(lines, 1):
        if line.startswith("victory        ") and ("BLAKE3 " in line or "binary fingerprint unavailable" in line):
            binary_headers += 1
        # Timestamps are only used to reject regressions; file order is an
        # emission-order proxy, not a fence or execution timestamp.
        try:
            stamp = datetime.fromisoformat(line.split(maxsplit=1)[0])
        except (ValueError, IndexError):
            stamp = None
        if stamp is not None:
            if prior_time is not None:
                try:
                    if stamp < prior_time:
                        issues["log_time_regression"] += 1
                except TypeError:
                    issues["log_time_regression"] += 1
            prior_time = stamp
        if "victory_loader::ownership_observer:" in line:
            if "ownership observer armed:" in line:
                arms += 1
                armed = True
                if arms > 1:
                    incomplete = True
                continue
            if any(x in line for x in ("not armed", "observer stopped", "observer only supports", "rollback failed")):
                issues["observer_disabled_or_stopped"] += 1
                incomplete = True
                armed = False
                continue
            if "ownership candidate" not in line:
                continue
            try:
                f = fields(line)
                event = f["event"].strip('"')
                n = integer(f["seq"])
                if n != seq + 1:
                    issues["observer_sequence_gap_or_reorder"] += 1
                    incomplete = True
                seq = n
                if not armed:
                    issues["event_outside_armed_stream"] += 1
                    incomplete = True
                obj = integer(f["object"])
                gen = integer(f["generation"])
                if event == "create":
                    if gen in generations:
                        issues["duplicate_generation"] += 1
                        incomplete = True
                        continue
                    old = live.get(obj)
                    if old is not None:
                        old.end = line_no
                        old.end_reason = "replaced"
                        old.uncertainty.add("object_identity_reused")
                        issues["object_identity_reused"] += 1
                    c = Candidate(obj, gen, integer(f["address"]), integer(f["len"]),
                                  integer(f["resource"]), integer(f["bind"]),
                                  integer(f["memory"]), line_no)
                    if old is not None:
                        c.uncertainty.add("object_identity_reused")
                    replaced = f.get("replaced", "missing")
                    if replaced != ("None" if old is None else f"Some({old.generation})"):
                        c.uncertainty.add("replacement_field_mismatch")
                        incomplete = True
                    if not c.span:
                        c.uncertainty.add("invalid_or_unknown_interval")
                    generations[gen] = c
                    live[obj] = c
                elif event in ("release", "replace_unknown"):
                    c = generations.get(gen)
                    if c is None or live.get(obj) is not c:
                        issues["unmatched_release_or_replacement"] += 1
                        incomplete = True
                        continue
                    c.end, c.end_reason = line_no, event
                    del live[obj]
                    if any(v == gen for v in locks.values()):
                        c.uncertainty.add("release_with_open_lock")
                elif event == "lock":
                    c = generations.get(gen)
                    if c is None or live.get(obj) is not c:
                        issues["lock_unknown_or_stale_generation"] += 1
                        incomplete = True
                        continue
                    key = integer(f["lock"])
                    old = locks.get(key)
                    if old is not None:
                        generations[old].uncertainty.add("lock_identity_reused")
                        c.uncertainty.add("lock_identity_reused")
                        issues["lock_identity_reused"] += 1
                    if f.get("replaced") != ("None" if old is None else f"Some({old})"):
                        c.uncertainty.add("lock_replacement_field_mismatch")
                        incomplete = True
                    locks[key] = gen
                    c.locks += 1
                    raw = f.get("raw_mode", "None")
                    # Even Some(n) means a raw byte, not verified access mode.
                    m = re.fullmatch(r"Some\((\d+)\)", raw)
                    c.raw_modes[m[1] if m and int(m[1]) <= 255 else "unknown"] += 1
                    span = interval(integer(f["address"]), integer(f["len"]))
                    if span:
                        c.lock_spans.append(span)
                    if not span or overlap(span, c.span) != span[1] - span[0]:
                        c.uncertainty.add("lock_range_outside_logical_interval_or_alias")
                elif event in ("unlock", "lock_failed_reuse", "lock_replaced_unknown"):
                    key = integer(f["lock"])
                    old = locks.pop(key, None)
                    c = generations.get(gen)
                    if old != gen or c is None or c.object != obj:
                        issues["unmatched_lock_close"] += 1
                        incomplete = True
                    if c is not None:
                        actual = live.get(obj) is c
                        if f.get("current") != str(actual).lower():
                            c.uncertainty.add("close_current_field_mismatch")
                            incomplete = True
                        if not actual:
                            c.uncertainty.add("stale_lock_close")
                        if event != "unlock":
                            c.uncertainty.add(event)
                else:
                    issues["unknown_observer_event"] += 1
                    incomplete = True
            except (KeyError, ValueError, TypeError):
                issues["malformed_observer_event"] += 1
                incomplete = True
            continue

        if "victory_gpu::land::census:" in line:
            if "copy-back census per frame" in line:
                if land_window is not None:
                    finish_land()
                m = re.search(r': (\d+) copies;', line)
                land_count = int(m[1]) if m else 0
                land_rows = 0
                land_window = (previous_land, line_no)
                previous_land = line_no
                source_rows["land_census_headers"] += 1
            elif m := LAND.search(line):
                land_rows += 1
                evidence.append(dict(source="land_census", line=line_no,
                    window=land_window, address=int(m[1], 16), size=int(m[2], 16),
                    mapping=m[3], fetched_MB_per_frame=float(m[4]),
                    put_MB_per_frame=float(m[5]), touch_fault_reads_per_frame=float(m[6]),
                    touch_fault_writes_per_frame=float(m[7])))
        elif "host copies of 64 MiB and more:" in line and "victory_gpu::memcensus:" in line:
            source_rows["mem_census_headers"] += 1
            for m in MEM.finditer(line):
                evidence.append(dict(source="mem_census", line=line_no,
                    window=None, address=int(m[1], 16), size=int(m[2]) << 20,
                    size_is_floor_MiB=True, kind=m[3],
                    recorded_cpu_consumers=[s.strip() for s in m[4].split(",") if s.strip()]))
        elif "walls trace: a read-back lands in title memory" in line:
            f = fields(line)
            try:
                evidence.append(dict(source="wall_readback", line=line_no,
                    window=(line_no, line_no), address=integer(f["to"]),
                    size=integer(f["bytes"]), frame=integer(f["frame"])))
            except (KeyError, ValueError):
                issues["malformed_wall_readback"] += 1
        elif "walls trace: shader-written card buffers merged" in line:
            f = fields(line)
            found = list(WALL.finditer(line))
            try:
                if integer(f["count"]) > len(found):
                    issues["wall_merge_unlisted_buffers"] += integer(f["count"]) - len(found)
                frame = integer(f["frame"])
                for m in found:
                    evidence.append(dict(source="wall_merge", line=line_no,
                        window=None, address=int(m[1], 16), size=int(m[2], 16),
                        frame=frame, pieces=int(m[3]), fetched_bytes=int(m[4]), written_bytes=int(m[5])))
            except (KeyError, ValueError):
                issues["malformed_wall_merge"] += 1

    if land_window is not None:
        finish_land()
    for gen in locks.values():
        generations[gen].uncertainty.add("open_lock_at_log_end")
    if not arms:
        issues["no_observer_arm"] += 1
    mixed_runs = binary_headers > 1 or arms > 1
    if binary_headers > 1:
        issues["multiple_binary_headers"] += binary_headers
    if binary_headers == 0:
        issues["binary_header_absent"] += 1
    if arms != 1 or issues["log_time_regression"] or binary_headers != 1:
        incomplete = True

    # Historical interval overlap, including address reuse after release.
    # Distinct objects with virtual overlap are ambiguous; non-overlap does
    # not establish lack of physical aliases. No address-only equivalence.
    ordered = sorted((c for c in generations.values() if c.span and not mixed_runs), key=lambda c: c.address)
    for i, a in enumerate(ordered):
        for j in range(i + 1, len(ordered)):
            b = ordered[j]
            if b.address >= a.span[1]:
                break
            if not overlap(a.span, b.span):
                continue
            concurrent = a.start < (b.end or float("inf")) and b.start < (a.end or float("inf"))
            why = "overlapping_live_virtual_intervals" if concurrent else "virtual_address_reused"
            a.uncertainty.add(why)
            b.uncertainty.add(why)
            issues[why + "_pairs"] += 1

    correlations = []
    related = Counter()
    for e in evidence:
        source_rows[e["source"]] += 1
        span = interval(e["address"], e["size"])
        matches = []
        window = e["window"]
        for c in ordered:
            if not span or c.address >= span[1]:
                break
            n = overlap(c.span, span)
            if not n:
                continue
            if window is None or window[0] is None:
                # Delayed aggregate or lifetime counters: temporal scope
                # cannot be proven from the emission timestamp.
                relation = "time_scope_unknown"
            elif c.start <= window[0] and (c.end is None or c.end > window[1]):
                relation = "observed_generation_spans_emission_window"
            elif c.start <= window[1] and (c.end is None or c.end > window[0]):
                relation = "generation_partial_window"
            else:
                relation = "historical_address_only"
            matches.append(dict(generation=c.generation, object=c.object,
                                overlap_logical_bytes=n, relation=relation))
            related[c.generation] += 1
            if "mapped" in e.get("mapping", ""):
                c.uncertainty.add("mapped_copy_possible_physical_alias")
        correlations.append({**e, "candidates": matches,
            "identity": "unproven", "attributable_transfer_bytes": None,
            "identity_ambiguous": True,
            "unique_interval_candidate_spans_emission_window": len(matches) == 1 and not incomplete and
                matches[0]["relation"] == "observed_generation_spans_emission_window"})

    rows = []
    for c in generations.values():
        rows.append(dict(object=c.object, generation=c.generation,
            address=c.address, logical_bytes=c.size, resource=c.resource,
            bind=c.bind, memory=c.memory, create_line=c.start, end_line=c.end,
            end_reason=c.end_reason, observed_locks=c.locks,
            raw_modes=dict(c.raw_modes), unknown_access_mode_locks=c.locks,
            observed_lock_virtual_union_bytes=union_bytes(c.lock_spans),
            related_evidence_rows=related[c.generation],
            uncertainty=sorted(c.uncertainty | {"physical_aliases_unproved",
                "cpu_access_coverage_unproved", "raw_modes_not_permissions",
                "gpu_write_intervals_unproved"}), safe_gpu_only=False))
    return dict(observer=dict(arms=arms, binary_headers=binary_headers, last_sequence=seq, incomplete_stream=incomplete,
                              mixed_runs_suspected=mixed_runs, correlations_suppressed=mixed_runs,
                              stream_end_certified=False,
                              complete_access_coverage=False, open_at_eof=len(live),
                              locks_at_eof=len(locks), issues=dict(issues)),
                candidates=rows, source_rows=dict(source_rows), correlations=correlations,
                limitations=[
                    "Single-process log required; sequence and emission order are not execution/fence order.",
                    "Creation generation is observer-local; no GPU log carries it.",
                    "Land census only lists top 12 copies, rounded decimal MB/frame, mapping kind cached per row.",
                    "Memory census lists copies >=64 MiB, floor MiB lengths and recorded CPU read sites only.",
                    "Wall merge rows are delayed and capped at 32; small wall readbacks cover only one row <=96 bytes.",
                    "Copy spans are not changed intervals; no periodic bytes apportioned to overlapping objects.",
                    "No consumer evidence is not evidence of no consumer; physical aliases and all CPU writes remain unknown.",
                ], safe_gpu_only_count=0)


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("log", type=Path, help="one process's full game.log")
    p.add_argument("--out", type=Path, required=True, help="private external JSON output")
    args = p.parse_args()
    # Do not put title-derived addresses into the source tree.
    repo = Path(__file__).resolve().parents[2]
    output = args.out.resolve()
    if output.is_relative_to(repo):
        p.error("output must be outside the repository")
    with args.log.open(encoding="utf-8-sig", errors="replace") as f:
        report = analyze(f)
    output.write_text(json.dumps(report, indent=2, allow_nan=False) + "\n", encoding="utf-8")
    print(f"{len(report['candidates'])} generations; {len(report['correlations'])} evidence rows; "
          f"safe GPU-only: 0; incomplete observer stream: {report['observer']['incomplete_stream']}")


if __name__ == "__main__":
    main()
