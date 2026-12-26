#!/usr/bin/env python3
"""Summarizes a flight-recorder trace (flight-<run>-<reason>.json, see docs/render/10-tools-and-debugging.md).

  summary.py TRACE                     per-second table: frames, card, events, switch counters; then per thread
  summary.py TRACE --window T0 T1      the same for the seconds [T0, T1) of the recorder's clock only
  summary.py TRACE --diff A0 A1 B0 B1  two windows side by side: per frame, the card, the threads, the spans, the counters
  summary.py TRACE --stalls N [--exe victory.exe]  what the N worst long frames and long spans were (default 8, in
                                       the first form too), and a table by cause. --exe names our addresses
  summary.py TRACE... --walls [MIN_MS] each stage's time a frame, p50/p95/p99 over the frames of MIN_MS or more (0: all)

Seconds are those of the recorder's clock (the first event is near 0); the table names them. Times of spans are
inclusive (a span holds those inside it), so threads' busy time is the union of their spans, not the sum.
"""
import argparse
import bisect
import collections
import json
import os
import re
import shutil
import subprocess
import sys


LIST_SPAN = "translating a list's calls"
RESET_SPAN = "resetting a host list"
OURS_SPAN = "work of ours in a list"
# spans of 5 ms or more that say their thread's time on a processor, by name
long_spans = collections.defaultdict(list)
# what tells a stall (dumps of the recorder of 22/12 on): long spans with their details by thread, the
# sampler's looks by thread, its (time, value) series, and the long frames
stall = {"spans": collections.defaultdict(list), "looks": collections.defaultdict(list),
         "memory": [], "hard": [], "frames": []}


def load(path):
    with open(path, encoding="utf-8") as f:
        d = json.load(f)
    threads, spans, marks = {}, collections.defaultdict(list), collections.defaultdict(list)
    long_spans.clear()
    for v in stall.values():
        v.clear()
    for e in d["traceEvents"]:
        ph = e.get("ph")
        if ph == "M":
            threads[e["tid"]] = e["args"]["name"]
        elif ph == "X":
            spans[e["tid"]].append((e["ts"] / 1e6, e["dur"] / 1e6, e["name"]))
            args = e.get("args", {})
            # a list chunk, work of ours in one or a reset of 5 ms or more says its thread's microseconds on a
            # processor (before 22/12's details, in `a`)
            ran = args.get("ran_us", args.get("a") or None)
            if e["name"] in (LIST_SPAN, RESET_SPAN, OURS_SPAN) and ran is not None and e["dur"] >= 5000:
                long_spans[e["name"]].append((e["ts"] / 1e6, e["dur"] / 1e3, ran / 1e3))
            if "ran_us" in args or "made" in args:
                stall["spans"][e["tid"]].append((e["ts"] / 1e6, e["dur"] / 1e6, e["name"], args))
        elif ph == "i":
            marks[e["name"]].append(e["ts"] / 1e6)
            value = e.get("args", {}).get("value")
            if e["name"] == "stack of a long span":
                stall["looks"][e["tid"]].append((e["ts"] / 1e6, e["args"]))
            elif e["name"] == "process memory: faults, commit MiB":
                stall["memory"].append((e["ts"] / 1e6, value & 0xffffffff, value >> 32))
            elif e["name"] == "process hard page faults":
                stall["hard"].append((e["ts"] / 1e6, value))
            elif e["name"] == "long frame: us, median us":
                stall["frames"].append((e["ts"] / 1e6, (value & 0xffffffff) / 1e6, (value >> 32) / 1e6))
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


# KWAIT_REASON, by what a stall of ours would call it. Left out: 5 (suspended). 30 to 33 and 38 are the quantum's
# end, an interrupt's dispatch, preemption and a yield: a thread that could have run.
WAIT_KINDS = (
    ("kernel", (0, 2, 9, 39)),            # Executive, PageIn, WrPageIn, WrPhysicalFault
    ("kernel lock", (27, 28, 29, 34, 35, 36)),  # WrResource, WrPushLock, WrMutex, fast and guarded mutexes, rundown
    ("lock", (21, 37)),                   # WrKeyedEvent, WrAlertByThreadId: SRW locks, mutexes, condvars, parks, channels
    ("memory manager", (1, 3, 8, 10, 18, 19)),  # free pages, pool, WrVirtualMemory, WrPageOut
    ("event", (4, 6, 7, 11, 13, 15, 16, 17, 20)),  # delays, user requests (events, handles), queues
    ("no processor", (30, 31, 32, 33, 38)),
)
CAUSES = {
    "worked": "worked",
    "worked, memory": "worked while the process took many faults or the thread made large allocations",
    "disk": "waited for memory from the disk",
    "call": "waited inside a system call (a driver, a file)",
    "kernel": "waited in the kernel (a page from the disk, or a system call)",
    "kernel lock": "waited for a lock in the kernel (memory being made or freed, a driver's)",
    "lock": "waited for another thread (lock, condition or channel)",
    "memory manager": "waited for the memory manager",
    "event": "waited for an event or slept",
    "no processor": "had no processor",
    "mixed": "off the processor for more than one reason",
    "unknown": "not told",
}
# A soft fault and fresh memory switch no thread, so they read as work: from this many faults in the process
# meanwhile (4 MiB touched for the first time), or this much made and freed by the thread, the work says so.
MANY_FAULTS = 1000
MUCH_KIB = 4096
# The thread states of a look (`ThreadSystemThreadInformation`).
STATES = {1: "ready", 2: "running", 3: "standby", 5: "waiting", 7: "ready"}
# Spans that wait, or load, by design: the title's pacing, a present's turn, the storage workers' requests. They
# are said apart and left out of the stalls; what lies inside one is judged on its own.
BY_DESIGN = (
    "the title's frame wait",
    "the title's Present",
    "a present waits for the one before it to be sent",
    "streaming: a request",
    "streaming: mips::landed",
)
# The threads a frame goes through, said first in a long frame.
FRAME_THREADS = ("victory-list", "victory-submit", "victory-send")


def looks_of(tid, a, dur):
    return [args for t, args in stall["looks"][tid] if a <= t <= a + dur + 0.001]


def kind_of(reason):
    return next((name for name, bits in WAIT_KINDS if reason in bits), None)


def look_cause(x, hard_rose):
    """What one look of the sampler's says kept the thread off the processor; None when it ran (or for a dump
    whose looks say no state)."""
    state = x.get("state")
    if state in (1, 3, 7):
        return "no processor"
    if state != 5:
        return None
    kind = kind_of(x["wait"])
    if kind != "kernel":
        return kind
    # past a `syscall` instruction the thread is in the kernel for a call; anywhere else it waits for a page,
    # which is the disk's only when the process's hard faults rose around the span
    if x["syscall"]:
        return "call"
    return "disk" if hard_rose else "kernel"


def cause_of(tid, a, dur, args):
    """What a long span's time was, and every kind of wait it had. Off the processor, the looks' states name
    it; without one, the wait bits do only when they are of one kind (they hold no durations)."""
    if "ran_us" not in args:
        return "unknown", []
    ran = args["ran_us"] / 1e6
    waits = args.get("waits", 0)
    kinds = [name for name, bits in WAIT_KINDS if any(waits >> b & 1 for b in bits)]
    if ran >= 0.7 * dur:
        memory = around(stall["memory"], a, a + dur)
        faults = (memory[1][1] - memory[0][1]) & 0xffffffff if memory else 0
        busy = faults >= MANY_FAULTS or args.get("made_kib", 0) + args.get("freed_kib", 0) >= MUCH_KIB
        return ("worked, memory" if busy else "worked"), kinds
    hard = around(stall["hard"], a, a + dur)
    rose = bool(hard) and hard[1][1] != hard[0][1]
    seen = []
    for x in looks_of(tid, a, dur):
        cause = look_cause(x, rose)
        if cause and cause not in seen:
            seen.append(cause)
    seen = seen or kinds
    if not seen:
        return "no processor", kinds
    if len(seen) > 1:
        return "mixed", seen
    return seen[0], kinds


def outermost(items):
    """The long spans no other long span of their thread holds."""
    kept, end = [], -1.0
    for a, d, name, args in sorted(items, key=lambda s: (s[0], -s[1])):
        if a >= end - 1e-6:
            kept.append((a, d, name, args))
            end = a + d
    return kept


def plain(name):
    """A function's name without its generic arguments."""
    while True:
        cut = re.sub(r"<[^<>]*>", "", name)
        if cut == name:
            return name
        name = cut


def chain(names):
    """Callers, nearest first, up to where a thread's own start-up begins."""
    for i, n in enumerate(names):
        if "__rust_begin_short_backtrace" in n:
            return " < ".join(names[:i])
    return " < ".join(names)


class Names:
    """Function names of offsets in victory.exe, through llvm-symbolizer; else the offsets."""

    def __init__(self, exe, other):
        if not exe:
            found = other.get("exe")
            if found and os.path.isfile(found) and os.path.getsize(found) == other.get("exe_bytes"):
                exe = found
        self.exe = exe
        # the module name our own addresses go by in the dump
        self.module = re.split(r"[\\/]", exe or other.get("exe") or "victory.exe")[-1]
        self.tool = shutil.which("llvm-symbolizer") or shutil.which("llvm-symbolizer", path=r"C:\Program Files\LLVM\bin")
        self.known = {}

    def of(self, offsets):
        missing = [o for o in offsets if o not in self.known]
        if missing and self.exe and self.tool:
            # (a return address is just past its call: one byte back is inside it)
            out = subprocess.run([self.tool, "--relative-address", "--no-inlines", "--functions=short", "-C",
                                  "-e", self.exe] + [hex(o - 1) for o in missing], capture_output=True, text=True).stdout
            for o, block in zip(missing, out.strip().split("\n\n")):
                name = plain(block.split("\n")[0])
                if name and name != "??":
                    self.known[o] = name
        return [self.known.get(o, f"victory+{o:#x}") for o in offsets]


def around(series, a, b):
    """The last sample at or before `a` and the first at or after `b`."""
    times = [s[0] for s in series]
    i, j = bisect.bisect_right(times, a) - 1, bisect.bisect_left(times, b)
    return (series[i], series[j]) if i >= 0 and j < len(series) else None


def group(thread):
    thread = re.sub(r"^thread \d+$", "title thread", thread)
    return re.sub(r"[- ]\d+$", "", thread)


def say_span(threads, tid, span, spans, names, indent):
    a, dur, name, args = span
    cause, kinds = cause_of(tid, a, dur, args)
    print(f"{indent}{a:9.3f} s  {threads.get(tid, tid)}: {name}, {dur * 1e3:.1f} ms")
    said = CAUSES[cause]
    if "ran_us" in args:
        ran = args["ran_us"] / 1e3
        if cause.startswith("worked"):
            said += f": {ran:.1f} ms"
        elif cause == "mixed":
            said = (f"off the processor {dur * 1e3 - ran:.1f} ms, worked {ran:.1f} ms; reasons seen: "
                    f"{', '.join(CAUSES[k] for k in kinds)}")
        else:
            said += f": {dur * 1e3 - ran:.1f} ms off the processor, worked {ran:.1f} ms"
        also = [CAUSES[k] for k in kinds if k != cause and not (k == "kernel" and cause in ("disk", "call"))]
        if also and cause != "mixed":
            said += f"; also {', '.join(also)}"
        said += f"; {args['switches']} switches"
    looks = looks_of(tid, a, dur)
    where = []
    for x in looks:
        module = x["at"].split("+")[0]
        if module not in where:
            where.append(module)
    if where:
        said += f", in {', '.join(where)}"
    if "made" in args:
        said += (f", {args['made_kib'] / 1024:.0f} MB made in {args['made']} large allocations"
                 f" ({args['freed_kib'] / 1024:.0f} MB freed in {args['freed']})")
    memory = around(stall["memory"], a, a + dur)
    if memory:
        (_, f0, c0), (_, f1, c1) = memory
        said += f", {(f1 - f0) & 0xffffffff} faults and {c1 - c0:+d} MB commit in the process meanwhile"
    hard = around(stall["hard"], a, a + dur)
    if hard and hard[1][1] != hard[0][1]:
        said += f" ({hard[1][1] - hard[0][1]} hard faults in the {hard[1][0] - hard[0][0]:.0f} s around)"
    print(f"{indent}    {said}")
    # the longest span inside it, which names the part
    inner = [s for s in spans.get(tid, []) if s[0] >= a - 1e-6 and s[0] + s[1] <= a + dur + 1e-6 and s[1] < dur and s[2] != name]
    if inner:
        _, d, part = max(inner, key=lambda s: s[1])
        if d >= 0.2 * dur:
            print(f"{indent}    of it {d * 1e3:.1f} ms in '{part}'")
    for x in looks:
        kind = "in the kernel" if x["syscall"] else "not in a system call"
        if "state" in x:
            why = f" (reason {x['wait']})" if x["state"] == 5 else ""
            kind = f"{STATES.get(x['state'], x['state'])}{why}, {kind}"
        through = f", through {', '.join(t.split('+')[0] for t in x['through'])}" if x["through"] else ""
        module, offset = x["at"].rsplit("+", 1)
        at = x["at"]
        if module == names.module:
            # (`of` reads return addresses: the instruction itself is one past)
            at += f" ({names.of([int(offset, 16) + 1])[0]})"
        print(f"{indent}    stood {x['stood_us'] / 1e3:.1f} ms at {at}, {kind}{through}")
        if x["ours"]:
            print(f"{indent}      ours: {chain(names.of(x['ours']))}")


def print_stalls(other, threads, spans, t0, t1, most, names):
    found = {tid: outermost([x for x in v if x[2] not in BY_DESIGN]) for tid, v in stall["spans"].items()}
    every = [(tid, s) for tid, v in found.items() for s in v if t0 <= s[0] < t1]
    waiting = [(tid, s) for tid, v in stall["spans"].items() for s in v if s[2] in BY_DESIGN and t0 <= s[0] < t1]
    frames = sorted((f for f in stall["frames"] if t0 <= f[0] < t1), key=lambda f: -f[1])
    if not every and not waiting and not frames:
        print("\nstalls: no long span says what it was (none of 5 ms or more, or a dump made before the details)")
        return
    print(f"\nlong frames (over 1.5 x the median and 8 ms past it): {len(frames)}; the worst:")
    for end, took, median in frames[:most]:
        start = end - took
        print(f"  {start:9.3f} s  a frame of {took * 1e3:.1f} ms (median {median * 1e3:.1f})")
        hit = sorted(((min(end, a + d) - max(start, a), tid, (a, d, n, g)) for tid, (a, d, n, g) in every
                      if a < end and a + d > start),
                     key=lambda h: (not str(threads.get(h[1], "")).startswith(FRAME_THREADS), -h[0]))
        for _, tid, span in hit[:3]:
            say_span(threads, tid, span, spans, names, "    ")
        if not hit:
            print("      no span of ours of 5 ms or more ran in it (or its thread's ring no longer holds it)")
    print(f"\nlong spans (5 ms or more): {len(every)}; the worst:")
    shown = collections.Counter()
    for tid, span in sorted(every, key=lambda x: -x[1][1]):
        # two of a kind at most, so that one busy kind of span does not hide the others
        kind = (group(threads.get(tid, str(tid))), span[2])
        if shown[kind] < 2 and sum(shown.values()) < most:
            shown[kind] += 1
            say_span(threads, tid, span, spans, names, "  ")
    table = collections.defaultdict(lambda: [0, 0.0, 0.0])
    where = collections.defaultdict(lambda: [0, 0.0, 0.0])
    for tid, (a, d, name, args) in every:
        cause, _ = cause_of(tid, a, d, args)
        for row in (table[cause], where[(group(threads.get(tid, str(tid))), name, cause)]):
            row[0] += 1
            row[1] += d * 1e3
            row[2] = max(row[2], d * 1e3)
    width = max(len(v) for v in CAUSES.values())
    print(f"\nby cause (long spans, each with all inside it):\n  {'':{width}s} {'count':>6s} {'ms':>9s} {'worst':>7s}")
    for cause, (n, total, worst) in sorted(table.items(), key=lambda kv: -kv[1][1]):
        print(f"  {CAUSES[cause]:{width}s} {n:6d} {total:9.0f} {worst:7.1f}")
    print(f"\nby thread, span and cause (top {most * 2}):")
    for (th, name, cause), (n, total, worst) in sorted(where.items(), key=lambda kv: -kv[1][1])[: most * 2]:
        print(f"  {th[:18]:18s} {name[:40]:40s} {CAUSES[cause][:40]:40s} {n:5d} {total:8.0f} {worst:7.1f}")
    if waiting:
        by = collections.defaultdict(lambda: [0, 0.0, 0.0])
        for tid, (a, d, name, args) in waiting:
            row = by[(group(threads.get(tid, str(tid))), name)]
            row[0] += 1
            row[1] += d * 1e3
            row[2] = max(row[2], d * 1e3)
        print("\nwaits and loading by design (5 ms or more; not counted above):")
        for (th, name), (n, total, worst) in sorted(by.items(), key=lambda kv: -kv[1][1]):
            print(f"  {th[:18]:18s} {name[:52]:52s} {n:6d} {total:9.0f} {worst:7.1f}")


# The stages of the CPU chain, for --walls. A frame is from one present mark to the next, the marks of the
# thread that prepares submissions (victory-submit, "the line").
STAGES = [
    "interval",
    "line: its jobs, less named waits",
    "  of which the stale pass (title bytes under writes)",
    "line: named waits inside those jobs",
    "line: in the present job",
    "busiest list thread, less named waits",
    "mean list thread, less named waits",
    "relay, less its fetch",
    "send thread in ExecuteCommandLists",
]
# Spans that are a thread standing for a landing, the card or the submission lock (whose holder, in the
# records of 20/12, was a list thread standing for a landing). A stage span's own time is work: the stale
# pass ("submit: title bytes under flights' writes") is the line and its pool merging, not a wait. A copy's
# merge lock, a pool's turn and a touch that lands what was left on the card have spans since 22/12 (they
# stay in the work of older records); the send thread's waits have none and stay in the work.
WAITS = (
    "waiting for landings",
    "settling flights",
    "submit: the submission lock",
    "a submission waits for BVH compacted sizes",
    "waiting for a copy's merge lock",
    "waiting for a pool's turn",
    "a touch lands what was left on the card",
    "waiting for Streamline's calls",
    "waiting for a Streamline frame token",
)
# A list's close standing for the heap's views; the views it then makes itself are work.
VIEWS_WAIT = "a list's close waits for the heap's views"
VIEWS_MADE = "the heap's views, made by the list that waited for them"
# The relay's submission of the fetch and its stand for the card. Its stage span around it is work.
RELAY_FETCH = "landing: fetching pieces"
STALE = "submit: title bytes under flights' writes"


def without(items, cut):
    """The time `items` cover that `cut` does not."""
    return union(items + cut) - union(cut)


def waits_of(found):
    waits = [(x, y) for x, y, n in found if n.startswith(WAITS)]
    made = [(x, y) for x, y, n in found if n == VIEWS_MADE]
    for x, y, n in found:
        if n == VIEWS_WAIT:
            for p, q in sorted(made):
                if q > x and p < y:
                    if p > x:
                        waits.append((x, p))
                    x = max(x, q)
            if y > x:
                waits.append((x, y))
    return waits


def frame_walls(threads, spans, marks, min_ms):
    """One list per stage, ms a frame. Frames from before every ring began are left out: a ring keeps only its
    last events, so a thread has no spans there."""
    named = collections.defaultdict(list)
    for tid, items in spans.items():
        name = threads.get(tid, str(tid))
        named["list" if name.startswith("victory-list") else name].append(sorted((a, a + d, n) for a, d, n in items))
    need = [t for k in ("victory-submit", "victory-send", "victory-relay", "list") for t in named.get(k, [])]
    if not named.get("victory-submit") or not named.get("list"):
        return [[] for _ in STAGES]
    covered = max(t[0][0] for t in need if t)
    presents = sorted(t for t in marks.get("present", []) if t >= covered)
    cursors = {}

    def inside(items, a, b):
        # (Frames come in order: what ended well before this one is passed for good.)
        i = cursors.get(id(items), 0)
        while i < len(items) and items[i][1] < a - 1.0:
            i += 1
        cursors[id(items)] = i
        found = []
        for x, y, n in items[i:]:
            if x >= b:
                break
            if y > a:
                found.append((max(x, a), min(y, b), n))
        return found

    out = [[] for _ in STAGES]
    for a, b in zip(presents, presents[1:]):
        if (b - a) * 1e3 < min_ms:
            continue
        line = inside(named["victory-submit"][0], a, b)
        jobs = [(x, y) for x, y, n in line if n.startswith("the line:") and n != "the line: a present"]
        waits = waits_of(line)
        work = without(jobs, waits)
        lists = []
        for t in named["list"]:
            found = inside(t, a, b)
            lists.append(without([(x, y) for x, y, _ in found], waits_of(found)))
        relay = [(x, y, n) for t in named.get("victory-relay", []) for x, y, n in inside(t, a, b)]
        fetch = [(x, y) for x, y, n in relay if n == RELAY_FETCH]
        send = [(x, y) for t in named.get("victory-send", []) for x, y, n in inside(t, a, b)
                if n.startswith("ExecuteCommandLists")]
        values = [
            b - a,
            work,
            without([(x, y) for x, y, n in line if n == STALE], waits),
            union(jobs) - work,
            union([(x, y) for x, y, n in line if n == "the line: a present"]),
            max(lists),
            sum(lists) / len(lists),
            without([(x, y) for x, y, _ in relay], fetch),
            union(send),
        ]
        for column, value in zip(out, values):
            column.append(value * 1e3)
    return out


def print_walls(paths, min_ms):
    total = [[] for _ in STAGES]
    print("traces: frames taken, and why each was dumped (a dump made for a drop or a freeze is of bad moments)")
    for path in paths:
        other, threads, spans, marks = load(path)
        more_columns = frame_walls(threads, spans, marks, min_ms)
        print(f"  {os.path.basename(path)}: {len(more_columns[0])} ({other['reason']})")
        for column, more in zip(total, more_columns):
            column.extend(more)
    frames = len(total[0])
    print(f"{frames} frames of {min_ms:g} ms or more in {len(paths)} traces; ms a frame (a stage's time is the union of its spans)")
    if not frames:
        return
    print(f"  {'':54s} {'p50':>7s} {'p95':>7s} {'p99':>7s}  over 16.7 ms")
    for name, column in zip(STAGES, total):
        v = sorted(column)
        q = [v[min(len(v) - 1, int(len(v) * p))] for p in (0.5, 0.95, 0.99)]
        over = 100.0 * sum(x > 16.7 for x in v) / len(v)
        print(f"  {name:54s} {q[0]:7.2f} {q[1]:7.2f} {q[2]:7.2f}  {over:5.1f} %")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("trace", nargs="+")
    ap.add_argument("--walls", nargs="?", const=0.0, type=float, metavar="MIN_MS")
    ap.add_argument("--window", nargs=2, type=float)
    ap.add_argument("--diff", nargs=4, type=float, metavar=("A0", "A1", "B0", "B1"))
    ap.add_argument("--top", type=int, default=12)
    ap.add_argument("--stalls", type=int, default=8, metavar="N")
    ap.add_argument("--exe", help="the victory.exe of the run, its .pdb beside it")
    a = ap.parse_args()
    if a.walls is not None:
        print_walls(a.trace, a.walls)
        return
    if len(a.trace) > 1:
        ap.error("more than one trace only with --walls")
    other, threads, spans, marks = load(a.trace[0])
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
    print("\n  at s   fps  card ms/fr (ours+compute)  idle  subs/fr  events/fr  memory (GiB; page faults in the second)  counters")
    for s in other["seconds"]:
        t = s["at_us"] / 1e6
        if t0 <= t < t1:
            c = " ".join(f"{k}={n}" + (f"/{v}" if v else "") for k, (n, v) in s["counters"].items())
            # (dumps from 22/12 on)
            if "ram_free_mib" in s:
                c = (f"ram {s['ram_free_mib'] / 1024:4.1f} free{' PRESSURE' if s['ram_pressure'] else ''}, "
                     f"commit {s['commit_left_mib'] / 1024:4.1f} left, card {s['card_used_mib'] / 1024:4.1f}"
                     f"/{s['card_budget_mib'] / 1024:4.1f}, faults {s['page_faults']}  {c}")
            print(f"{t:6.0f} {s['frames'] / s['secs']:5.1f}  {s['card_ours_ms'] + s['card_compute_ms']:7.2f} ({s['card_ours_ms']:.2f}+{s['card_compute_ms']:.2f})  {s['idle_ms']:5.2f}  {s['subs']:6.1f}  {s['events']:8.0f}  {c}")
    last = other["seconds"][-1]["at_us"] / 1e6 if other["seconds"] else 0
    W = window_stats(other, threads, spans, marks, t0, min(t1, last + 2))
    nf = max(W["frames"], 1)
    for span_name, what in ((LIST_SPAN, "list chunks"), (OURS_SPAN, "works of ours in lists"), (RESET_SPAN, "resets of host lists")):
        found = [(wall, ran) for t, wall, ran in long_spans[span_name] if t0 <= t < t1]
        if found:
            blocked = sum(1 for wall, ran in found if ran < wall / 2)
            print(f"\n{what} of 5 ms or more: {len(found)}, {sum(w for w, _ in found):.0f} ms long, "
                  f"{sum(r for _, r in found):.0f} ms of it on a processor; {blocked} less than half on one (blocked or preempted)")
    if any(W["why"]):
        labels = ["title had not called", "ours before the hand-over", "handed over, not taken up", "send thread work and call", "after the call", "other paths"]
        print("\ncard idle between sends, ms/frame by cause: " + ", ".join(f"{n} {v:.2f}" for n, v in zip(labels, W["why"])))
    print("\nthreads: busy ms/frame (union of spans), by thread in the window:")
    for name, v in sorted(W["busy"].items(), key=lambda kv: -kv[1])[: a.top]:
        print(f"  {name:40s} {v * 1e3 / nf:7.2f}")
    print(f"\nspans, inclusive ms/frame (top {a.top}):")
    for (th, name), v in sorted(W["byname"].items(), key=lambda kv: -kv[1])[: a.top]:
        print(f"  {th[:24]:24s} {name[:60]:60s} {v * 1e3 / nf:7.2f}")
    if a.stalls > 0:
        print_stalls(other, threads, spans, t0, t1, a.stalls, Names(a.exe, other))


if __name__ == "__main__":
    sys.exit(main())
