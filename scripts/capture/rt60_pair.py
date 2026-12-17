"""Compare two complete native RT-on captures, without calling FPS from a replay.

The review JSON records independent workload, camera, visual and RT checks.
This tool validates the timing/identity evidence; it cannot do those reviews.
"""

import argparse
import json
import math
import re
from pathlib import Path

from ladder_receipt import receipt, text


def assessment(control, candidate, review):
    issues = []
    for name, arm in (("control", control), ("candidate", candidate)):
        if arm.get("eligible_for_visual_review") is not True or arm.get("issues"):
            issues.append(f"{name}: ladder coverage or workload eligibility failed")
        goal = arm.get("native_goal", {})
        if goal.get("complete_qpc_intervals") is not True or goal.get("fg_counters_zero") is not True:
            issues.append(f"{name}: full native gameplay or FG-off evidence missing")
        p95 = goal.get("p95_ms")
        if type(p95) not in (float, int) or not math.isfinite(p95) or p95 <= 0:
            issues.append(f"{name}: invalid gameplay p95")
        if arm.get("rt_builds_observed") is not True:
            issues.append(f"{name}: increasing host TLAS build count not observed")

    sha = control.get("sha256", "")
    if not re.fullmatch(r"[0-9a-f]{64}", sha) or sha != candidate.get("sha256"):
        issues.append("the captures do not use the same verified executable")
    if control.get("measure_seconds") != candidate.get("measure_seconds"):
        issues.append("the declared measurement windows are different lengths")
    if review.get("preset") != "Series X" or review.get("rt_backend") != "host-dxr":
        issues.append("Series X / host DXR settings were not established")
    for field in (
        "matched_effective_settings", "matched_workload", "camera_response_checked",
        "rt_consumption_checked", "visual_parity_checked",
    ):
        if review.get(field) is not True:
            issues.append(f"independent review missing: {field}")

    a, b = control.get("native_goal", {}), candidate.get("native_goal", {})
    comparable = not issues
    if comparable and (
        b.get("timing_pass") is not True or b.get("over_50_ms") != 0
        or b["p95_ms"] > 16.667 or b["p95_ms"] > a["p95_ms"]
    ):
        issues.append("candidate misses 16.667 ms / zero >50 ms intervals or regresses p95")
    return {
        "comparable": comparable,
        "target_met": not issues,
        "control": a,
        "candidate": b,
        "p95_delta_ms": b["p95_ms"] - a["p95_ms"] if comparable else None,
        "issues": issues,
        "scope": "native base-present QPC; reviewed image, settings, RT and workload are external evidence",
    }


def from_capture(directory):
    result = receipt(directory)
    # sha256sum writes the executable hash as its first column.
    result["sha256"] = text(directory / "binary-sha256.txt").split()[0].lower()
    start, end = result["window"]
    result["measure_seconds"] = end - start
    log = text(directory / "game.log")
    tops = [
        int(n) for n in re.findall(
            r"host ray tracing \(VICTORY_RT_HOST\): since the start \d+ builds, (\d+) top-level builds", log
        )
    ]
    # This only proves that the host builder ran. It does not prove the
    # actual rays consumed those structures or cover full gameplay.
    result["rt_builds_observed"] = len(tops) >= 2 and tops[-1] > tops[0]
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("control", type=Path)
    parser.add_argument("candidate", type=Path)
    parser.add_argument("--review", type=Path, required=True)
    args = parser.parse_args()
    try:
        review = json.loads(text(args.review))
        if not isinstance(review, dict):
            raise ValueError("review must be a JSON object")
        result = assessment(from_capture(args.control), from_capture(args.candidate), review)
        report = json.dumps(result, indent=2, allow_nan=False)
    except (OSError, ValueError, KeyError, IndexError, TypeError) as error:
        result = {"comparable": False, "target_met": False, "issues": [str(error)]}
        report = json.dumps(result, indent=2)
    print(report)
    return 0 if result["target_met"] else 2


if __name__ == "__main__":
    raise SystemExit(main())
