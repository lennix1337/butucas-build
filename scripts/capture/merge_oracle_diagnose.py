"""Analyze sampled landing merge oracle logs, never predict bus savings.

The Meter's landing reports are distinct from the release FPS line. Each
counter is swapped BEFORE its line is printed. With a single sequential
Meter, the preceding-preceding report's completion is a conservative lower
bound on the previous reset, even if a silent reset intervenes. Require
that bound and the current report's last retained line inside the window.
The first two observed reports cannot establish that bound.

The oracle samples card fetches only; landed counts are rounded per frame
and mix PC-side and card-side paths. There is no exact candidate denominator
or frame count in these lines. Never multiply sample totals by 64.
"""

import argparse
import json
import math
import re
import statistics
from datetime import datetime
from pathlib import Path


FIELDS = ("samples", "invalid", "piece_bytes", "eligible", "excluded",
          "changed_bytes", "byte_runs", "cell_payload_bytes", "cell_runs",
          "modeled_bytes")
HIST = ("1", "2-4", "5-16", "17-64", "65+")
ORACLE = re.compile(
    r"landing merge oracle 1/64: " +
    " ".join(rf"{name}=(\d+)" for name in FIELDS) +
    r" run_cells\[1,2-4,5-16,17-64,65\+\]=\[(\d+), (\d+), (\d+), (\d+), (\d+)\] scan_ns=(\d+)$"
)
NUM = r"(\d+(?:\.\d+)?)"
LANDING = re.compile(
    r"landing per frame \(VICTORY_LAND=([01]), (\d+) threads\): which pieces to fetch " +
    NUM + r" ms, then the fetches \(the relay's line\); looking through copies in the PC's memory " +
    NUM + r" ms beside them and " + NUM + r" ms more; merging what was fetched " +
    NUM + r" ms \(" + NUM + r" ms on all threads, " + NUM + r" jobs\)"
)
LANDED = re.compile(
    r"landed per frame: " + NUM + r" pieces, " + NUM +
    r" with a new byte; of their " + NUM + r" pages of 4 KiB " + NUM +
    r" with a new byte \(" + NUM + r" MB\), " + NUM +
    r" MB in blocks of 32 bytes with one, " + NUM + r" MB put as dwords; " +
    NUM + r" pieces through a view of ours \(VICTORY_LAND_BESIDE=([01])\), " +
    NUM + r" through the title's; " + NUM + r" pages not there;.*\(VICTORY_LAND_SKIP=([01])\)$"
)
CENSUS = re.compile(
    r"copy-back census per frame \(VICTORY_LAND_CENSUS\): (\d+) copies; " +
    NUM + r" MB fetched, " + NUM + r" MB of it new bytes put into title memory, " +
    NUM + r" MB left on the card \(lazy\), " + NUM + r" MB of them already left,"
)
STAMP = re.compile(r"^(\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?Z)\s+")
ANSI = re.compile(r"\x1b\[[0-9;]*m")
# Meter reports at least one second apart. Nearby lines in the documented
# call order can be grouped; do not guess a join across a long logging gap.
GROUP_GAP = 0.25


def read_window(path):
    words = path.read_text(encoding="utf-8-sig").split()
    if len(words) != 2:
        raise ValueError("window must contain exactly two Unix timestamps")
    start, end = map(float, words)
    if not all(map(math.isfinite, (start, end))) or not start < end:
        raise ValueError("window must be finite and increasing")
    return start, end


def parse_oracle(message):
    match = ORACLE.fullmatch(message)
    if not match:
        raise ValueError("malformed/unsupported merge oracle line")
    numbers = list(map(int, match.groups()))
    if any(v >= 2**64 for v in numbers):
        raise ValueError("oracle counter exceeds u64")
    return dict(zip(FIELDS, numbers[:10])) | {
        "run_cells": dict(zip(HIST, numbers[10:15])), "scan_ns": numbers[15]
    }


def invariant_errors(c):
    """Independent relaxed swaps can split updates; quarantine, never repair."""
    s, p, e, x, d, br, cp, cr, m = (c[k] for k in FIELDS if k != "invalid")
    h = list(c["run_cells"].values())
    checks = (
        (s <= p <= s * 65536, "piece size/sample bound"),
        (p == e + x, "eligible + excluded != piece bytes"),
        (0 <= cr <= br <= d <= cp <= e, "changed/run/payload ordering"),
        (cp <= 32 * d, "cell payload exceeds 32 bytes per changed byte"),
        (sum(h) == cr, "run histogram != cell runs"),
        (sum(n * lo for n, lo in zip(h, (1, 2, 5, 17, 65))) <= d,
         "histogram minimum changed cells exceeds changed bytes"),
        (cp <= m <= min(e, cp + 8 * cr), "modeled payload bounds"),
        (not (d and not cr), "changed bytes without a cell run"),
        (s or not c["scan_ns"], "scan time without samples"),
        (s or c["invalid"], "empty emitted oracle report"),
    )
    return [message for ok, message in checks if not ok]


def metrics(message, pattern, names):
    match = pattern.match(message)
    if not match:
        raise ValueError("malformed landing/census report")
    values = dict(zip(names, map(float, match.groups())))
    if not all(map(math.isfinite, values.values())):
        raise ValueError("non-finite landing/census report")
    return values


def parse_reports(lines):
    """Single capture, ordered report batches; no inferred missing samples."""
    groups = []
    unmatched = 0
    previous = None
    order = {"oracle": 0, "landing": 1, "landed": 2, "census": 3}
    for number, raw in enumerate(lines, 1):
        line = ANSI.sub("", raw.rstrip())
        kind = None
        for prefix, key in (("landing merge oracle ", "oracle"),
                            ("landing per frame (VICTORY_LAND=", "landing"),
                            ("landed per frame:", "landed"),
                            ("copy-back census per frame (VICTORY_LAND_CENSUS)", "census")):
            if prefix in line:
                kind = key
                message = line[line.index(prefix):]
                break
        if kind is None:
            continue
        try:
            stamp = STAMP.match(line)
            if not stamp:
                raise ValueError("report lacks UTC timestamp")
            at = datetime.fromisoformat(stamp[1].replace("Z", "+00:00")).timestamp()
            if previous is not None and at < previous:
                raise ValueError("nonmonotonic report timestamp")
            previous = at
            if kind == "oracle":
                value = parse_oracle(message)
            elif kind == "landing":
                value = metrics(message, LANDING, (
                    "land_on", "threads", "gather_ms", "scan_beside_ms", "scan_more_ms",
                    "card_merge_ms", "card_merge_all_threads_ms", "jobs"))
            elif kind == "landed":
                value = metrics(message, LANDED, (
                    "pieces", "new_pieces", "page_segments", "new_page_segments",
                    "new_page_equiv_mib", "new_blocks_mib", "put_dwords_mib",
                    "beside_pieces", "beside_on", "direct_pieces", "missing_segments", "skip_on"))
            else:
                value = metrics(message, CENSUS, (
                    "copies", "fetched_mb_decimal", "put_mb_decimal", "lazy_mb_decimal",
                    "already_lazy_mb_decimal"))
            group = groups[-1] if groups else None
            close = group is not None and at - group["start"] <= GROUP_GAP
            if close and order[kind] > order[group["last_kind"]]:
                group[kind] = value
                group["end"] = at
                group["last_kind"] = kind
            elif kind in ("oracle", "landing"):
                if close:
                    raise ValueError("ambiguous repeated/out-of-order report within batch")
                groups.append({"start": at, "end": at, "last_kind": kind, kind: value})
            else:
                # A standalone secondary report has no demonstrated reset
                # group (e.g. filtered or truncated log); never guess a join.
                unmatched += 1
        except ValueError as exc:
            raise ValueError(f"line {number}: {exc}") from exc
    return groups, unmatched


def ratio(a, b):
    return a / b if b else None


def summarize(rows, kind):
    """Unweighted distribution of rounded per-frame report means, not frames."""
    values = [r[kind] for r in rows if kind in r]
    if not values:
        return None
    return {"reports": len(values), "mean_of_report_means": {
        key: statistics.fmean(v[key] for v in values) for key in values[0]
        if key not in ("land_on", "threads", "beside_on", "skip_on")
    }, "settings": {key: sorted({v[key] for v in values})
                    for key in ("land_on", "threads", "beside_on", "skip_on") if key in values[0]}}


def analyze(lines, window):
    groups, unmatched = parse_reports(lines)
    start, end = window
    if not math.isfinite(start) or not math.isfinite(end) or not start < end:
        raise ValueError("invalid analysis window")
    retained, dropped, bad = [], [], []
    for i, group in enumerate(groups):
        lower = groups[i - 2]["end"] if i >= 2 else None
        if lower is None or lower < start or group["end"] > end:
            dropped.append(group)
            continue
        retained.append(group | {"conservative_lower_bound": lower})
    good = []
    for row in retained:
        if "oracle" not in row:
            continue
        errors = invariant_errors(row["oracle"])
        if errors:
            bad.append({"report_end_unix": row["end"], "errors": errors, "raw": row["oracle"]})
        else:
            good.append(row)
    total = {k: sum(r["oracle"][k] for r in good) for k in (*FIELDS, "scan_ns")}
    total["run_cells"] = {k: sum(r["oracle"]["run_cells"][k] for r in good) for k in HIST}
    attempted = total["samples"] + total["invalid"]
    return {
        "status": ("NO_WHOLE_REPORTS" if not retained else
                   "NO_VALID_ORACLE_REPORTS" if not good else
                   "NO_VALID_SAMPLES" if not total["samples"] else "OBSERVED_SAMPLES"),
        "window_unix": [start, end],
        "coverage": {
            "observed_report_groups": len(groups),
            "whole_groups": len(retained),
            "excluded_groups": len(dropped),
            "unmatched_secondary_lines": unmatched,
            "whole_groups_with_oracle": len(good) + len(bad),
            "whole_groups_without_oracle": len(retained) - len(good) - len(bad),
            "invariant_failed_groups": len(bad),
            "valid_oracle_group_fraction": ratio(len(good), len(retained)),
            "valid_samples": total["samples"], "invalid_samples": total["invalid"],
            "valid_sample_fraction": ratio(total["samples"], attempted),
            "nominal_sampling_one_in": 64,
            "actual_candidate_sampling_fraction": None,
        },
        "raw_sample_totals": total if good else None,
        "sample_ratios": ({
            "eligible_fraction": ratio(total["eligible"], total["piece_bytes"]),
            "changed_fraction_of_eligible": ratio(total["changed_bytes"], total["eligible"]),
            "cell_payload_fraction_of_eligible": ratio(total["cell_payload_bytes"], total["eligible"]),
            "modeled_fraction_of_eligible": ratio(total["modeled_bytes"], total["eligible"]),
            "mean_changed_bytes_per_byte_run": ratio(total["changed_bytes"], total["byte_runs"]),
            "mean_cell_payload_bytes_per_run": ratio(total["cell_payload_bytes"], total["cell_runs"]),
            "mean_scan_us_per_valid_sample": ratio(total["scan_ns"] / 1000, total["samples"]),
        } if good else None),
        "quarantined_oracle_reports": bad,
        "landing": summarize(retained, "landing"),
        "landed": summarize(retained, "landed"),
        "census": summarize(retained, "census"),
        "retained_report_bounds_unix": [[r["conservative_lower_bound"], r["end"]] for r in retained],
        "limits": [
            "Single sequential Meter log required; two prior observed reports establish conservative containment, not exact reset timestamps.",
            "Missing or silent reports are unknown, not zero; nearby secondary lines are associated only in source order.",
            "Per-counter relaxed swaps may straddle reporting periods; failed invariants are quarantined, passing invariants do not prove an atomic snapshot.",
            "Raw valid samples only; no exact eligible candidate denominator, no extrapolation by 64 or predicted bus savings.",
            "Modeled bytes omit framing, baseline/version and fallback metadata; not a producer eligibility proof.",
            "Scan time is diagnostic work; landing/census means are unweighted rounded per-frame reports, not matched frame measurements.",
            "Landing MB is MiB; census MB is decimal. No oracle line does not prove the switch was off.",
        ],
    }


def compare(observed, control):
    """Descriptive control deltas only; do not pair frame or sample IDs."""
    out = {}
    for kind in ("landing", "landed", "census"):
        a, b = observed[kind], control[kind]
        if a is None or b is None:
            continue
        if a["settings"] != b["settings"] or any(len(v) != 1 for v in a["settings"].values()):
            out[kind] = {"status": "SETTINGS_DIFFER"}
            continue
        x, y = a["mean_of_report_means"], b["mean_of_report_means"]
        out[kind] = {"status": "DESCRIPTIVE_ONLY", "observed_reports": a["reports"],
                     "control_reports": b["reports"],
                     "observed_minus_control": {k: x[k] - y[k] for k in x.keys() & y.keys()}}
    return out


def capture(path, window_path):
    if path.is_dir():
        path = path / "game.log"
    with path.open(encoding="utf-8-sig", errors="replace") as stream:
        return analyze(stream, read_window(window_path or path.with_name("window")))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("capture", type=Path, help="capture directory or game.log")
    parser.add_argument("--window-file", type=Path, help="default: sibling window")
    parser.add_argument("--control", type=Path, help="separate oracle-off capture directory or log")
    parser.add_argument("--control-window-file", type=Path, help="default: sibling control window")
    args = parser.parse_args()
    if args.control_window_file and not args.control:
        parser.error("--control-window-file requires --control")
    try:
        result = capture(args.capture, args.window_file)
        if args.control:
            control = capture(args.control, args.control_window_file)
            result["control"] = control
            result["control_comparison"] = compare(result, control)
    except (OSError, ValueError) as exc:
        parser.error(str(exc))
    print(json.dumps(result, indent=2, allow_nan=False))


if __name__ == "__main__":
    main()
