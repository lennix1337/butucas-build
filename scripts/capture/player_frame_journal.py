"""Read the compact player frame journal; never infer missing intervals.

The clock is the layer's CPU present boundary, not scanout or GPU completion.
World qualification is a five-second window, not per-frame scene identity.
An unfinished final batch is unknown; standalone hitch receipts can survive it.
"""

import argparse
import csv
import json
import re
from pathlib import Path

ANSI = re.compile(r"\x1b\[[0-9;]*m")
BATCH = re.compile(r"base interval batch \((CPU present boundaries|QPC incomplete)\)")
INTEGER = re.compile(r"\b([a-z_]+)=(\d+)\b")
ARRAY = re.compile(r"\b(qpc_ends|intervals_us)=\[([\d, ]*)\]")
WORLD = re.compile(r"\bworld_window=(None|Some\(true\)|Some\(false\))")
OPTIONAL = re.compile(r"\b(qpc_start|qpc_end)=(None|Some\((\d+)\))")


def parse(lines):
    batches, hitches, errors = [], {}, []
    for n, raw in enumerate(lines, 1):
        line = ANSI.sub("", raw)
        if "victory_gpu::frame_journal:" not in line:
            continue
        fields = {k: int(v) for k, v in INTEGER.findall(line)}
        if BATCH.search(line):
            try:
                first, last = fields["first"], fields["last"]
                if first < 1 or last < first:
                    raise ValueError("invalid ordinal range")
                world = WORLD.search(line).group(1)
                key, values = ARRAY.search(line).groups()
                values = [int(v) for v in values.split(",") if v.strip()]
                if len(values) != last - first + 1:
                    raise ValueError("array length disagrees with ordinal range")
                if key == "qpc_ends":
                    hz, start = fields["hz"], fields["qpc_start"]
                    if hz <= 0 or start <= 0:
                        raise ValueError("invalid QPC frequency/start")
                    ticks = [start, *values]
                    if any(b < a for a, b in zip(ticks, ticks[1:])):
                        raise ValueError("non-monotonic QPC")
                    durations = [b - a for a, b in zip(ticks, ticks[1:])]
                    ends = values
                else:
                    hz, start, ends, durations = 1_000_000, None, None, values
                batches.append((first, last, world, hz, start, ends, durations, n))
            except (KeyError, ValueError, AttributeError) as exc:
                errors.append(f"line {n}: invalid batch: {exc}")
        elif "base hitch (CPU present boundaries)" in line:
            try:
                index = fields["interval"]
                bounds = {k: int(v) if v else None for k, _, v in OPTIONAL.findall(line)}
                start, end, hz = bounds.get("qpc_start"), bounds.get("qpc_end"), fields["hz"]
                exact = start is not None and end is not None and hz > 0 and end >= start
                if exact and (end - start) * 20 <= hz:
                    raise ValueError("QPC hitch does not exceed 50 ms")
                if index in hitches:
                    raise ValueError("duplicate hitch ordinal")
                hitches[index] = (start, end, hz, exact, n)
            except (KeyError, ValueError) as exc:
                errors.append(f"line {n}: invalid hitch: {exc}")

    rows, gaps, previous_end, previous_qpc, previous_hz = [], [], 0, None, None
    for first, last, world, hz, start, ends, durations, n in sorted(batches, key=lambda b: (b[0], b[1], b[-1])):
        if first <= previous_end:
            errors.append(f"line {n}: overlapping or duplicate batch")
            continue
        if first > previous_end + 1:
            gaps.append([previous_end + 1, first - 1])
        elif previous_qpc is not None and start is not None and (start != previous_qpc or hz != previous_hz):
            errors.append(f"line {n}: discontinuous QPC across adjacent batches")
        for i, duration in enumerate(durations):
            end = ends[i] if ends is not None else None
            begin = (start if i == 0 else ends[i - 1]) if ends is not None else None
            rows.append({"interval": first + i, "world_window": world, "clock": "qpc" if ends is not None else "us",
                         "start_qpc": begin, "end_qpc": end, "hz": hz, "duration_ticks": duration,
                         "ms": duration * 1000 / hz, "over_50ms": duration * 20 > hz})
        previous_end, previous_qpc, previous_hz = last, ends[-1] if ends else None, hz
    by_index = {r["interval"]: r for r in rows}
    orphan_hitches = []
    for index, (start, end, hz, exact, n) in sorted(hitches.items()):
        row = by_index.get(index)
        if row is None:
            orphan_hitches.append({"interval": index, "start_qpc": start, "end_qpc": end, "hz": hz,
                                   "exact_qpc": exact, "ms": (end-start)*1000/hz if exact else None})
        elif exact and row["clock"] == "qpc" and (start, end, hz) != (row["start_qpc"], row["end_qpc"], row["hz"]):
            errors.append(f"line {n}: standalone hitch conflicts with batch")
    missing_hitch_receipts = [r["interval"] for r in rows if r["clock"] == "qpc" and r["over_50ms"] and r["interval"] not in hitches]
    world = [r for r in rows if r["world_window"] == "Some(true)" and r["clock"] == "qpc"]
    durations = sorted(r["ms"] for r in world)
    summary = {"intervals": len(rows), "last_complete_interval": previous_end, "gaps": gaps,
               "errors": errors, "unmeasured_final_tail": True, "orphan_hitches": orphan_hitches,
               "missing_hitch_receipts": missing_hitch_receipts, "world_qpc_intervals": len(world),
               "world_qpc_over_50ms": sum(r["over_50ms"] for r in world),
               "world_qpc_p95_ms": durations[(len(durations)-1)*95//100] if durations else None,
               "world_qpc_max_ms": durations[-1] if durations else None,
               "coverage_note": "Observed CPU present intervals only. No claim of complete session, per-frame scene identity or scanout."}
    return rows, summary


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("log", type=Path)
    p.add_argument("--csv", type=Path, required=True)
    args = p.parse_args()
    with args.log.open(encoding="utf-8", errors="replace") as source:
        rows, summary = parse(source)
    if not rows:
        raise SystemExit("No usable frame journal batches; no complete interval claims")
    with args.csv.open("w", encoding="utf-8", newline="") as dest:
        writer = csv.DictWriter(dest, fieldnames=list(rows[0]))
        writer.writeheader()
        writer.writerows(rows)
    print(json.dumps(summary, indent=2))
    if summary["errors"] or summary["gaps"] or summary["missing_hitch_receipts"]:
        raise SystemExit(2)


if __name__ == "__main__":
    main()
