"""Audit the per-present XeSS correlation trace, not actual display scanouts.

Use an independently verified contiguous gameplay frame range. A missing or
duplicate record never qualifies as successful generation.
"""

import argparse
from collections import Counter
import json
import re


ELIGIBILITY = re.compile(r"present eligibility frame=(\d+) id=(\d+) latency=(true|false) sources=(true|false) eligible=(true|false)")
# tracing puts the message before its fields in the current log formatter.
STATUS = re.compile(r"SDK present status id=(\d+) code=(-?\d+) result=(-?\d+) enabled=(\d+) frames=(\d+) requested=(true|false)")
HISTORY = re.compile(r"tag history frame=(\d+) id=(\d+) ui=(\d+) reset=(true|false) camera_reset=(true|false)")


def audit(lines, first, last):
    if first < 0 or last < first:
        raise ValueError("invalid frame range")
    eligibility, status, history = {}, {}, {}
    duplicates = set()
    for line in lines:
        if "victory_gpu::xess::correlation:" not in line:
            continue
        for pattern, records in ((ELIGIBILITY, eligibility), (STATUS, status), (HISTORY, history)):
            match = pattern.search(line)
            if match:
                fields = match.groups()
                key = int(fields[0])
                if key in records:
                    duplicates.add((pattern.pattern, key))
                records[key] = fields[1:]
                break
    reasons = Counter()
    longest = streak = 0
    worst = None
    id_counts = Counter(int(item[0]) for item in eligibility.values())
    for frame in range(first, last + 1):
        item = eligibility.get(frame)
        reason = "missing eligibility"
        if item and (ELIGIBILITY.pattern, frame) not in duplicates:
            identifier, latency, sources, eligible = item
            identifier = int(identifier)
            result = status.get(identifier)
            if id_counts[identifier] != 1 or (STATUS.pattern, identifier) in duplicates:
                reason = "ambiguous ID/status"
            elif result is None:
                reason = "missing SDK status"
            else:
                code, fg_result, enabled, frames = map(int, result[:4])
                requested = result[4] == "true"
                if code < 0 or fg_result < 0 or code in (4, 5, 6) or fg_result in (4, 6) or frames not in (1, 2):
                    reason = "invalid SDK status"
                elif frames == 2 and enabled == 1 and requested and eligible == "true" and latency == "true":
                    reason = "generated"
                elif not requested or not enabled:
                    reason = ("latency and sources missing" if latency == sources == "false" else
                              "latency missing" if latency == "false" else
                              "sources missing" if sources == "false" else "other disabled")
                elif fg_result == 3:
                    tag = history.get(frame)
                    reason = ("history reset" if tag and int(tag[0]) == identifier and tag[2] == "true"
                              and (HISTORY.pattern, frame) not in duplicates else "SDK history bootstrap")
                else:
                    reason = "SDK did not generate"
        reasons[reason] += 1
        if reason == "generated":
            streak = 0
        else:
            streak += 1
            if streak > longest:
                longest = streak
                worst = [frame - streak + 1, frame]
    total = last - first + 1
    generated = reasons["generated"]
    return {"first": first, "last": last, "base_frames": total, "verified_generated": generated,
            "verified_2x_fraction": generated / total, "verified_multiplier_lower_bound": 1 + generated / total,
            "longest_missing_generation_streak": longest, "worst_streak_frames": worst,
            "reasons": dict(reasons), "all_generated": generated == total,
            "scope": "SDK status only; gameplay and display cadence require independent verification"}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("log")
    parser.add_argument("--first", type=int, required=True)
    parser.add_argument("--last", type=int, required=True)
    args = parser.parse_args()
    with open(args.log, encoding="utf-8", errors="replace") as lines:
        receipt = audit(lines, args.first, args.last)
    print(json.dumps(receipt, indent=2))
    return 0 if receipt["all_generated"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
