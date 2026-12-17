"""Classify observed release drop reports; never certify fidelity or waive a gate.

Single-process release log. frames::presented logs the FPS row, then
draw::drop_reasons_line and its missing-host subset with the same AT_RATE
frame denominator. The FPS calculation itself has a different time window.
Counters are independently sampled/swapped before the lines print.
Retain only whole conservatively bounded reporting periods, not estimated
frame counts. Missing reason/subset rows are unknown, not zero.
"""

import argparse
import json
import math
import re
import statistics
from datetime import datetime
from pathlib import Path


REASONS = (
    "diagnostics intentionally skipped pipeline",
    "disabled structure builder stage",
    "dispatch missing host pipeline",
    "dispatch could not bind",
    "mesh dispatch did not run",
    "draw did not run",
    "indexed draw did not run",
)
STATES = (
    "null pipeline", "intentionally left out", "refused", "idle",
    "never queued", "making", "queued", "made since lookup",
)
POLICY = REASONS[:2]
MISSING = REASONS[2]
OTHER = REASONS[3:]
TRANSIENT = ("making", "queued", "made since lookup")
OTHER_STATE = ("null pipeline", "idle", "never queued")
REASON_PREFIX = "VICTORY_DROP_REASONS per frame: "
STATE_PREFIX = "missing dispatch host states (subset of drop reasons): "
FPS = re.compile(
    r"([0-9]+\.[0-9]) fps, ([0-9]+\.[0-9]) ms/frame \(release\), "
    r"([0-9]+) draws/frame, ([0-9]+\.[0-9]) dropped, ([0-9]+) pipelines being made"
)
STAMP = re.compile(r"^(\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?Z)\s+")
TARGET = "victory_gpu::frames: "
ANSI = re.compile(r"\x1b\[[0-9;]*m")
RATE = re.compile(r"(.+) ([0-9]+\.[0-9])/frame")
# Same synchronous call sequence. A delayed/unassociated row is unknown,
# not joined to a different reporting period using nearest timestamp.
GROUP_GAP = 0.25


def check_window(window):
    start, end = window
    if not math.isfinite(start) or not math.isfinite(end) or start >= end:
        raise ValueError("window must be finite and increasing")


def read_window(path):
    words = path.read_text(encoding="utf-8-sig").split()
    if len(words) != 2:
        raise ValueError("window must contain exactly two Unix timestamps")
    window = tuple(map(float, words))
    check_window(window)
    return window


def tenths(value):
    whole, fraction = value.split(".")
    n = int(whole) * 10 + int(fraction)
    if n > 10 * (2**64 - 1):
        raise ValueError("reported rate exceeds u64 bound")
    return n


def labels(text, allowed):
    """Retain emitted zeros separately from omitted zero-count labels."""
    if text == "none":
        return {}
    result = {}
    for item in text.split(", "):
        match = RATE.fullmatch(item)
        if not match or match[1] not in allowed:
            raise ValueError("unknown or malformed drop classification label")
        if match[1] in result:
            raise ValueError("duplicate drop classification label")
        result[match[1]] = tenths(match[2])
    # The formatter preserves the known enum order, which also catches
    # accidental concatenation of incompatible report formats.
    if list(result) != [name for name in allowed if name in result]:
        raise ValueError("drop classification labels out of order")
    return result


def parse_line(raw):
    line = ANSI.sub("", raw.rstrip())
    if TARGET not in line:
        return None
    message = line.split(TARGET, 1)[1]
    if message.startswith("VICTORY_DROP_REASONS per frame:"):
        kind = "reasons"
        value = labels(message.removeprefix(REASON_PREFIX), REASONS)
    elif message.startswith("missing dispatch host states (subset of drop reasons):"):
        kind = "subset"
        value = labels(message.removeprefix(STATE_PREFIX), STATES)
    elif "(release)" in message and (" fps," in message or "ms/frame" in message):
        match = FPS.fullmatch(message)
        if not match:
            raise ValueError("malformed release FPS report")
        fps, ms, draws, dropped, queue = match.groups()
        value = {"fps": tenths(fps) / 10, "ms_per_frame": tenths(ms) / 10,
                 "draws_per_frame": int(draws), "dropped_tenths": tenths(dropped),
                 "pipelines_being_made": int(queue)}
        if any(value[k] >= 2**64 for k in ("draws_per_frame", "pipelines_being_made")):
            raise ValueError("release counter exceeds u64")
        kind = "fps"
    else:
        # Includes capped per-pipeline detail lines; never count as events.
        return None
    match = STAMP.match(line)
    if not match:
        raise ValueError("drop report lacks UTC timestamp")
    at = datetime.fromisoformat(match[1].replace("Z", "+00:00")).timestamp()
    return kind, at, value


def reports(lines):
    groups = []
    orphans = {"reasons": 0, "subset": 0}
    last_at = None
    for number, line in enumerate(lines, 1):
        try:
            parsed = parse_line(line)
            if parsed is None:
                continue
            kind, at, value = parsed
            if last_at is not None and at < last_at:
                raise ValueError("nonmonotonic drop report timestamp")
            last_at = at
            current = groups[-1] if groups else None
            if kind == "fps":
                if current is not None and at - current["start"] <= GROUP_GAP:
                    raise ValueError("ambiguous duplicate release FPS report")
                groups.append({"start": at, "end": at, "fps": value})
            elif current is None or at - current["start"] > GROUP_GAP:
                orphans[kind] += 1
            elif kind in current:
                raise ValueError("duplicate classification report in FPS period")
            elif kind == "subset" and "reasons" not in current:
                # No way to associate a subset with its missing-host parent.
                orphans[kind] += 1
            else:
                if kind == "reasons" and "subset" in current:
                    raise ValueError("classification report out of source order")
                current[kind] = value
                current[kind + "_at"] = at
                current["end"] = at
        except ValueError as exc:
            raise ValueError(f"line {number}: {exc}") from exc
    return groups, orphans


def residual(parent, labels):
    # Integer tenths prevent a floating-point residual being confused with
    # a real mismatch. Each emitted value rounds to the nearest tenth.
    total = sum(labels.values())
    delta = parent - total
    band = (1 + len(labels)) * .05
    return {
        "parent_per_frame": parent / 10,
        "classified_per_frame": total / 10,
        "signed_residual_per_frame": delta / 10,
        "positive_unclassified_residual_per_frame": max(0, delta) / 10,
        "classification_excess_per_frame": max(0, -delta) / 10,
        "rounding_only_bound_per_frame": band,
        "outside_rounding_only_bound": 2 * abs(delta) > 1 + len(labels),
        "classified_to_parent_rate_ratio": total / parent if parent else None,
    }


def rate_sum(counts, names):
    return sum(counts.get(name, 0) for name in names) / 10


def reason_detail(fps, counts):
    return {
        "labels_per_frame": {k: counts.get(k, 0) / 10 for k in REASONS},
        "emitted_labels": list(counts),
        "intentional_policy_labels_per_frame": rate_sum(counts, POLICY),
        "missing_host_dispatch_per_frame": counts.get(MISSING, 0) / 10,
        "other_observed_nonpolicy_stops_per_frame": rate_sum(counts, OTHER),
        "residual": residual(fps["dropped_tenths"], counts),
    }


def subset_detail(reasons, counts):
    return {
        "labels_per_frame": {k: counts.get(k, 0) / 10 for k in STATES},
        "emitted_labels": list(counts),
        "intentional_left_out_subset_per_frame": counts.get("intentionally left out", 0) / 10,
        "observed_transient_subset_per_frame": rate_sum(counts, TRANSIENT),
        "observed_refused_subset_per_frame": counts.get("refused", 0) / 10,
        "other_observed_subset_per_frame": rate_sum(counts, OTHER_STATE),
        "residual": residual(reasons.get(MISSING, 0), counts),
    }


def mean(rows, key):
    return statistics.fmean(row[key] for row in rows) if rows else None


def summarize(rows, kind, labels):
    selected = [r[kind] for r in rows if r[kind] is not None]
    if not selected:
        return None
    measures = {k: mean(selected, k) for k in selected[0]
                if k.endswith("_per_frame") and k != "labels_per_frame"}
    res = [r["residual"] for r in selected]
    parent_sum = sum(r["parent_per_frame"] for r in res)
    class_sum = sum(r["classified_per_frame"] for r in res)
    return {
        "reports": len(selected),
        "mean_of_report_means_per_frame_by_label": {
            k: statistics.fmean(r["labels_per_frame"][k] for r in selected) for k in labels
        },
        "mean_of_report_means": measures,
        "residual_mean_of_report_means": {
            k: mean(res, k) for k in res[0] if k.endswith("_per_frame")
        },
        "reports_outside_rounding_only_bound": sum(r["outside_rounding_only_bound"] for r in res),
        "classified_to_parent_ratio_of_report_rate_sums": class_sum / parent_sum if parent_sum else None,
    }


def analyze(lines, window):
    check_window(window)
    start, end = window
    groups, orphans = reports(lines)
    retained = []
    anchors = {"reasons": [], "subset": []}
    for i, group in enumerate(groups):
        lower = groups[i - 2]["end"] if i >= 2 else None
        # Each stream independently needs evidence that its own previous
        # reset was inside the window. Missing historical subset is unknown.
        own_lower = {k: anchors[k][-2] if len(anchors[k]) >= 2 else None for k in anchors}
        for k in anchors:
            if k in group:
                anchors[k].append(group[k + "_at"])
        if lower is None or lower < start or group["end"] > end:
            continue
        row = {
            "conservative_report_bounds_unix": [lower, group["end"]],
            "fps_report_unix": group["start"],
            "fps": {k: v for k, v in group["fps"].items() if k != "dropped_tenths"},
            "dropped_per_frame": group["fps"]["dropped_tenths"] / 10,
            "reasons": None, "subset": None,
            "reasons_status": "ABSENT_UNKNOWN", "subset_status": "ABSENT_UNKNOWN",
        }
        for k in anchors:
            if k in group:
                row[k + "_status"] = "UNANCHORED_PERIOD"
        if "reasons" in group and own_lower["reasons"] is not None and own_lower["reasons"] >= start:
            row["reasons"] = reason_detail(group["fps"], group["reasons"])
            row["reasons_status"] = "OBSERVED"
            row["reasons_bounds_unix"] = [own_lower["reasons"], group["reasons_at"]]
            if "subset" in group and own_lower["subset"] is not None and own_lower["subset"] >= start:
                row["subset"] = subset_detail(group["reasons"], group["subset"])
                row["subset_status"] = "OBSERVED"
                row["subset_bounds_unix"] = [own_lower["subset"], group["subset_at"]]
        retained.append(row)
    n = len(retained)
    classified = [r for r in retained if r["reasons"] is not None]
    nested = [r for r in retained if r["subset"] is not None]
    # Coverage of the missing parent *reports*, not extrapolated counts.
    missing = [r for r in classified if r["reasons"]["missing_host_dispatch_per_frame"] > 0
               or MISSING in r["reasons"]["emitted_labels"]]
    missing_covered = [r for r in missing if r["subset"] is not None]
    queue = [r["fps"]["pipelines_being_made"] for r in retained]
    return {
        "status": ("NO_WHOLE_RELEASE_REPORTS" if not n else
                   "NO_WHOLE_REASON_REPORTS" if not classified else "OBSERVED_CLASSIFICATION"),
        "window_unix": list(window),
        "coverage": {
            "observed_release_reports": len(groups),
            "whole_release_reports": n,
            "excluded_release_reports": len(groups) - n,
            "unassociated_lines": orphans,
            "whole_reason_reports": len(classified),
            "reason_absent_reports": sum(r["reasons_status"] == "ABSENT_UNKNOWN" for r in retained),
            "reason_unanchored_reports": sum(r["reasons_status"] == "UNANCHORED_PERIOD" for r in retained),
            "whole_subset_reports": len(nested),
            "subset_absent_reports": sum(r["subset_status"] == "ABSENT_UNKNOWN" for r in retained),
            "subset_unanchored_reports": sum(r["subset_status"] == "UNANCHORED_PERIOD" for r in retained),
            "missing_host_label_reports": len(missing),
            "missing_host_label_reports_with_subset": len(missing_covered),
            "missing_host_label_report_coverage": len(missing_covered) / len(missing) if missing else None,
            "missing_host_rate_sum_with_subset_fraction": (
                sum(r["reasons"]["missing_host_dispatch_per_frame"] for r in missing_covered) /
                sum(r["reasons"]["missing_host_dispatch_per_frame"] for r in missing)
                if any(r["reasons"]["missing_host_dispatch_per_frame"] for r in missing) else None),
        },
        "release_dropped_mean_of_report_means_per_frame": mean(retained, "dropped_per_frame"),
        "reasons": summarize(retained, "reasons", REASONS),
        "missing_dispatch_subset": summarize(retained, "subset", STATES),
        "warm_queue_observations": {
            "reports": len(queue), "zero_queue_reports": queue.count(0),
            "nonzero_queue_reports": sum(q > 0 for q in queue),
            "max_pipelines_being_made": max(queue) if queue else None,
            "last_pipelines_being_made": queue[-1] if queue else None,
        },
        "periods": retained,
        "limits": [
            "Single sequential release process assumed; prior-prior report completion bounds previous reset. First two reports and boundary periods are excluded. No guessed five-second interval.",
            "FPS rate and AT_RATE drop denominator are not the same window calculation. Rates are rounded; means weight reports equally, not frames.",
            "Independent relaxed counter observations and rounding can create positive or negative residuals; no exact equality or causal attribution is asserted.",
            "Intentional policy labels are code classifications, not fidelity certificates. Missing-host states are a subset, never added to parent drop totals.",
            "Except immutable left-out policy, host states are observed after failed lookup; even zero queued pipelines is only an instantaneous observation.",
            "Absent historical subcensus or unassociated reports are unknown, not zero. Bounded per-pipeline detail lines are not event counts.",
            "This report does not certify fidelity, determine displayed FPS, or waive the ladder gate.",
        ],
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("capture", type=Path, help="capture directory or game.log")
    parser.add_argument("--window-file", type=Path, help="default: sibling window")
    args = parser.parse_args()
    path = args.capture / "game.log" if args.capture.is_dir() else args.capture
    try:
        with path.open(encoding="utf-8-sig", errors="replace") as stream:
            result = analyze(stream, read_window(args.window_file or path.with_name("window")))
    except (OSError, ValueError, OverflowError) as exc:
        parser.error(str(exc))
    print(json.dumps(result, indent=2, allow_nan=False))


if __name__ == "__main__":
    main()
