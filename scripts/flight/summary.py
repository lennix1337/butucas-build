#!/usr/bin/env python3
"""Summarizes a flight-recorder trace (flight-<run>-<reason>.json, see docs/render/10-tools-and-debugging.md).

  summary.py TRACE                     per-second table: frames, card, events, switch counters; then per thread
  summary.py TRACE --window T0 T1      the same for the seconds [T0, T1) of the recorder's clock only
  summary.py TRACE --diff A0 A1 B0 B1  two windows side by side: per frame, the card, the threads, the spans, the counters

Seconds are those of the recorder's clock (the first event is near 0); the table names them. Times of spans are
inclusive (a span holds those inside it), so threads' busy time is the union of their spans, not the sum.
"""
import argparse
import collections
import json
import sys


def load(path):
    with open(path, encoding="utf-8") as f:
        d = json.load(f)
    threads, spans, marks = {}, collections.defaultdict(list), collections.defaultdict(list)
    for e in d["traceEvents"]:
        ph = e.get("ph")
        if ph == "M":
            threads[e["tid"]] = e["args"]["name"]
        elif ph == "X":
            spans[e["tid"]].append((e["ts"] / 1e6, e["dur"] / 1e6, e["name"]))
        elif ph == "i":
            marks[e["name"]].append(e["ts"] / 1e6)
    return d["otherData"], threads, spans, marks


def union(intervals):
    total, end = 0.0, None
    for a, b in sorted(intervals):
        if end is None or a > end:
            total += b - a
            end = b
        elif b > end:
            total += b - end
            end = b
    return total


def window_stats(other, threads, spans, marks, t0, t1):
    frames = sum(1 for t in marks.get("present", []) if t0 <= t < t1)
    secs = [s for s in other["seconds"] if t0 <= s["at_us"] / 1e6 < t1]
    sec_total = sum(s["secs"] for s in secs)
    nf = sum(s["frames"] for s in secs) or frames
    card = sum((s["card_ours_ms"] + s["card_compute_ms"]) * s["frames"] for s in secs) / nf if nf else 0.0
    idle = sum(s["idle_ms"] * s["frames"] for s in secs) / nf if nf else 0.0
    # the card's idle time by cause (dumps from 4/12 on; older ones have none)
    why = [sum(s.get("idle_why_ms", [0] * 6)[k] * s["frames"] for s in secs) / nf if nf else 0.0 for k in range(6)]
    counters = collections.Counter()
    for s in secs:
        for k, (n, v) in s["counters"].items():
            counters[k] += n
    busy, byname = {}, collections.defaultdict(float)
    for tid, items in spans.items():
        mine = [(a, a + d) for a, d, _ in items if t0 <= a < t1]
        if mine:
            busy[threads.get(tid, str(tid))] = union(mine)
        for a, d, name in items:
            if t0 <= a < t1:
                byname[(threads.get(tid, str(tid)), name)] += d
    return dict(frames=nf, wall=(sec_total or (t1 - t0)), card=card, idle=idle, why=why, counters=counters, busy=busy, byname=byname)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("trace")
    ap.add_argument("--window", nargs=2, type=float)
    ap.add_argument("--diff", nargs=4, type=float, metavar=("A0", "A1", "B0", "B1"))
    ap.add_argument("--top", type=int, default=12)
    a = ap.parse_args()
    other, threads, spans, marks = load(a.trace)
    print(f"dump reason: {other['reason']}; switches read: {other['switches'] or '(none)'}")
    print(f"VICTORY variables set: {other['env'] or '(none)'}")
    if a.diff:
        A = window_stats(other, threads, spans, marks, a.diff[0], a.diff[1])
        B = window_stats(other, threads, spans, marks, a.diff[2], a.diff[3])
        fa, fb = max(A["frames"], 1), max(B["frames"], 1)
        print(f"\nframes: A {A['frames']} ({A['frames'] / max(A['wall'], 1e-9):.1f}/s)   B {B['frames']} ({B['frames'] / max(B['wall'], 1e-9):.1f}/s)")
        print(f"card ms/frame: A {A['card']:.2f}  B {B['card']:.2f}  (B-A {B['card'] - A['card']:+.2f}); idle between ours: A {A['idle']:.2f} B {B['idle']:.2f}")
        print("\nthread busy ms/frame (union of its spans):")
        for name in sorted(set(A["busy"]) | set(B["busy"])):
            x, y = A["busy"].get(name, 0) * 1e3 / fa, B["busy"].get(name, 0) * 1e3 / fb
            if max(x, y) >= 0.05:
                print(f"  {name:40s} A {x:7.2f}  B {y:7.2f}  {y - x:+7.2f}")
        rows = []
        for key in set(A["byname"]) | set(B["byname"]):
            x, y = A["byname"].get(key, 0) * 1e3 / fa, B["byname"].get(key, 0) * 1e3 / fb
            rows.append((abs(y - x), key, x, y))
        print(f"\nspans by change, inclusive ms/frame (top {a.top}):")
        for _, (th, name), x, y in sorted(rows, reverse=True)[: a.top]:
            print(f"  {th[:24]:24s} {name[:56]:56s} A {x:7.2f}  B {y:7.2f}  {y - x:+7.2f}")
        print("\ncounters per frame:")
        for k in sorted(set(A["counters"]) | set(B["counters"])):
            print(f"  {k:40s} A {A['counters'][k] / fa:9.2f}  B {B['counters'][k] / fb:9.2f}")
        return
    t0, t1 = a.window if a.window else (0.0, 1e12)
    print("\n  at s   fps  card ms/fr (ours+compute)  idle  subs/fr  events/fr  counters")
    for s in other["seconds"]:
        t = s["at_us"] / 1e6
        if t0 <= t < t1:
            c = " ".join(f"{k}={n}" + (f"/{v}" if v else "") for k, (n, v) in s["counters"].items())
            print(f"{t:6.0f} {s['frames'] / s['secs']:5.1f}  {s['card_ours_ms'] + s['card_compute_ms']:7.2f} ({s['card_ours_ms']:.2f}+{s['card_compute_ms']:.2f})  {s['idle_ms']:5.2f}  {s['subs']:6.1f}  {s['events']:8.0f}  {c}")
    last = other["seconds"][-1]["at_us"] / 1e6 if other["seconds"] else 0
    W = window_stats(other, threads, spans, marks, t0, min(t1, last + 2))
    nf = max(W["frames"], 1)
    if any(W["why"]):
        labels = ["title had not called", "ours before the hand-over", "handed over, not taken up", "send thread work and call", "after the call", "other paths"]
        print("\ncard idle between sends, ms/frame by cause: " + ", ".join(f"{n} {v:.2f}" for n, v in zip(labels, W["why"])))
    print("\nthreads: busy ms/frame (union of spans), by thread in the window:")
    for name, v in sorted(W["busy"].items(), key=lambda kv: -kv[1])[: a.top]:
        print(f"  {name:40s} {v * 1e3 / nf:7.2f}")
    print(f"\nspans, inclusive ms/frame (top {a.top}):")
    for (th, name), v in sorted(W["byname"].items(), key=lambda kv: -kv[1])[: a.top]:
        print(f"  {th[:24]:24s} {name[:60]:60s} {v * 1e3 / nf:7.2f}")


if __name__ == "__main__":
    sys.exit(main())
