"""Compare independent memory_series.py captures (in bytes, not pagefile I/O).

Select equivalent gameplay windows explicitly; the tool cannot prove scene,
settings, or workload equivalence. Missing EX2/system counters stay unknown.
"""

import argparse
import csv
import json
import statistics
from pathlib import Path


FIELDS = (
    "private_bytes", "process_commit_bytes", "peak_process_commit_bytes",
    "working_set_bytes", "peak_working_set_bytes", "private_working_set_bytes",
    "shared_commit_bytes", "physical_available_bytes", "system_commit_limit_bytes",
    "system_commit_available_bytes",
)
REQUIRED = {"unix_ns", "pid", "creation_ticks", "private_bytes", "working_set_bytes"}
HEADROOM = {"physical_available_bytes", "system_commit_available_bytes"}


def load(path, start_ns=None, end_ns=None):
    samples = []
    with Path(path).open(newline="", encoding="utf-8-sig") as source:
        reader = csv.DictReader(source)
        columns = reader.fieldnames or []
        if len(set(columns)) != len(columns) or not REQUIRED.issubset(columns):
            raise ValueError(f"{path}: missing or duplicate CSV columns")
        identity = previous = None
        for n, row in enumerate(reader, 2):
            if None in row or any(value is None for value in row.values()):
                raise ValueError(f"{path}:{n}: invalid CSV row width")
            try:
                current = tuple(int(row[key]) for key in ("pid", "creation_ticks"))
                instant = int(row["unix_ns"])
                values = {field: int(row[field]) if row.get(field, "").strip() else None for field in FIELDS}
            except ValueError as exc:
                raise ValueError(f"{path}:{n}: invalid integer counter") from exc
            if min(*current, instant) <= 0 or any(v is not None and v < 0 for v in values.values()):
                raise ValueError(f"{path}:{n}: invalid negative counter or identity")
            if values["private_bytes"] is None or values["working_set_bytes"] is None:
                raise ValueError(f"{path}:{n}: missing required process counter")
            if identity is not None and current != identity:
                raise ValueError(f"{path}:{n}: process identity changed")
            if previous is not None and instant <= previous:
                raise ValueError(f"{path}:{n}: timestamps must increase")
            identity, previous = current, instant
            if (start_ns is None or instant >= start_ns) and (end_ns is None or instant < end_ns):
                samples.append((instant, values))
    if not samples:
        raise ValueError(f"{path}: no samples in selected window")
    return identity, samples


def quantile(values, percent):
    # Nearest rank, no floating-point conversion of byte counters.
    ordered = sorted(values)
    return ordered[max(0, (len(ordered) * percent + 99) // 100 - 1)]


def summarize(capture):
    (pid, creation_ticks), samples = capture
    metrics = {}
    for field in FIELDS:
        values = [v[field] for _, v in samples if v[field] is not None]
        if not values:
            metrics[field] = {"coverage": 0, "values": None}
            continue
        bounds = {"min": min(values), "p05": quantile(values, 5)} if field in HEADROOM else {
            "p95": quantile(values, 95), "max": max(values),
        }
        metrics[field] = {"coverage": len(values), "values": {"median": statistics.median(values), **bounds}}
    return {"pid": pid, "creation_ticks": creation_ticks, "samples": len(samples),
            "first_ns": samples[0][0], "last_ns": samples[-1][0], "metrics": metrics}


def compare(before, after):
    left, right = summarize(before), summarize(after)
    delta = {}
    for field in FIELDS:
        a, b = left["metrics"][field], right["metrics"][field]
        # Partial coverage is reported but must not yield a misleading delta.
        delta[field] = None if a["coverage"] != left["samples"] or b["coverage"] != right["samples"] else {
            key: b["values"][key] - value for key, value in a["values"].items()
        }
    return {"before": left, "after": right, "delta_after_minus_before_bytes": delta,
            "warning": "Independent samples; workload equivalence unverified. Commit and working set overlap; neither proves paging."}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("before", type=Path)
    parser.add_argument("after", type=Path)
    for side in ("before", "after"):
        parser.add_argument(f"--{side}-start-ns", type=int)
        parser.add_argument(f"--{side}-end-ns", type=int)
    parser.add_argument("--json", type=Path, help="write to a new file, never overwrite")
    args = parser.parse_args()
    try:
        result = compare(load(args.before, args.before_start_ns, args.before_end_ns),
                         load(args.after, args.after_start_ns, args.after_end_ns))
        if args.json:
            with args.json.open("x", encoding="utf-8") as out:
                json.dump(result, out, indent=2)
                out.write("\n")
        print(json.dumps(result, indent=2))
    except (OSError, ValueError) as exc:
        parser.error(str(exc))


if __name__ == "__main__":
    main()
