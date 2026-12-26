#!/usr/bin/env python3
"""What list translation costs the frame, from flight records.

  list_waits.py TRACE...

`summary.py --walls` gives each stage's busy time a frame. The list threads are a pool beside the title, so
their busy time is not time the frame waits for them. This reads the wait itself: the time the submitting
thread ("the line") is in no job while a submission the title made waits for it, and what the list threads do
meanwhile.

The records do not say which call a job came from, so the wait is read twice, and every figure is given both ways:

- "dated": the wait begins with the first call of the title's after the line's previous job began, or with the
  previous job's end where the next job is a submission and no call was open in the gap (it was in the line
  already). The line time before that is "the title had not submitted". A submission queued behind the previous
  job while a later one is called in the gap is still dated late, so this can understate the wait.
- "upper": every moment the line is in no job counts, whenever the title submitted. It overstates: it holds the
  title not submitting and stands at a memory value while lists happen to be translated.

Neither sees a list thread outside its chunks (the look at the records before a chunk, a wake): that line time is
"none busy". The line's own stats line ("stands of that thread by what its oldest entry stood at") tells the causes
apart. The what-ifs take the wait off the frame's interval in full, as if nothing else then held the line: bounds
on what each could give, for the frames of the record.
"""
import bisect
import collections
import itertools
import os
import sys

# (`python -I` leaves the script's folder off the path.)
sys.path.append(os.path.dirname(os.path.abspath(__file__)))
from summary import LIST_SPAN, load  # noqa: E402

LINE = "victory-submit"
PRESENT_JOB = "the line: a present"
CALL = "the title's ExecuteCommandLists"
CLOSE = "the title's Close"
# A present job this long in a frame: the card holds it.
PRESENT_HOLDS_US = 10_000
SUBMISSION_JOBS = ("the line: a submission", "the line: submissions joined")
# A list the line waited for that began this long after the wait did was not taken at once.
LATE_US = 100
# Two chunks of a thread this close are one run of one list (a chunk boundary inside `Recording::run`).
SAME_RUN_US = 20
LONG_LEFT_US = 2_000


def merged(intervals):
    out = []
    for a, b in sorted(intervals):
        if out and a <= out[-1][1]:
            out[-1][1] = max(out[-1][1], b)
        else:
            out.append([a, b])
    return out


def top_level(items):
    """The spans of one thread that no other span of it holds, as (start, end, name)."""
    out, end = [], 0.0
    for a, d, n in sorted(items, key=lambda x: (x[0], -x[1])):
        if a >= end - 1e-3:
            out.append((a, a + d, n))
            end = a + d
    return out


def runs_of(items):
    """A list thread's runs of chunks that end a list (they hold the title's Close), as lists of (start, end)."""
    chunks = sorted((a, a + d) for a, d, n in items if n == LIST_SPAN)
    closes = sorted(a for a, _, n in items if n == CLOSE)
    out, run = [], []
    for a, b in chunks:
        if run and a - run[-1][1] > SAME_RUN_US:
            run = []
        run.append((a, b))
        i = bisect.bisect_left(closes, a)
        if i < len(closes) and closes[i] <= b:
            out.append(run)
            run = []
    return out


def frames_of(path, upper):
    """One dict a frame of the trace at `path`, times in microseconds; `upper`: which reading of the wait."""
    _, threads, spans, marks = load(path)
    # (`load` gives seconds; microseconds here.)
    spans = {t: [(a * 1e6, d * 1e6, n) for a, d, n in items] for t, items in spans.items()}
    presents = sorted(t * 1e6 for t in marks.get("present", []))
    line = [t for t in spans if threads.get(t) == LINE]
    lists = [t for t in spans if threads.get(t, "").startswith("victory-list")]
    if not line or not lists or len(presents) < 2:
        return []
    covered = max(min(a for a, _, _ in spans[t]) for t in line + lists)
    presents = [p for p in presents if p >= covered]
    frames = [dict(interval=b - a, present=0.0, title=0.0, busy=collections.Counter(), quiet=0.0, long=0.0, late=0.0, late_idle=0.0, again=0.0, long_cases=0, late_cases=0,
                   longest=0.0)
              for a, b in zip(presents, presents[1:])]

    def split(a, b):
        """[a, b) cut at the presents, as (frame, from, to)."""
        a, b = max(a, presents[0]), min(b, presents[-1])
        while a < b:
            k = bisect.bisect_right(presents, a) - 1
            to = min(presents[k + 1], b)
            yield frames[k], a, to
            a = to

    events = []
    for t in lists:
        for a, b in merged([(a, a + d) for a, d, n in spans[t] if n == LIST_SPAN]):
            events += [(a, 1), (b, -1)]
    events.sort()
    when, count, n = [], [], 0
    for t, step in events:
        n += step
        when.append(t)
        count.append(n)

    def below_six(a, b):
        """The time of [a, b) with fewer than six list threads in a chunk."""
        total, j = 0.0, bisect.bisect_right(when, a) - 1
        while a < b:
            to = min(when[j + 1], b) if j + 1 < len(when) else b
            if j < 0 or count[j] < 6:
                total += to - a
            a, j = to, j + 1
        return total

    runs = [r for t in lists for r in runs_of(spans[t])]
    runs.sort(key=lambda r: r[-1][1])
    ends = [r[-1][1] for r in runs]
    for r in runs:
        total = sum(y - x for x, y in r)
        for f, _, _ in split(r[-1][1] - 1, r[-1][1]):
            f["longest"] = max(f["longest"], total)

    open_calls = sorted((a, a + d) for items in spans.values() for a, d, n in items if n == CALL)
    calls = [a for a, _ in open_calls]
    # The latest end of the calls begun so far.
    reach = list(itertools.accumulate((b for _, b in open_calls), max))
    previous_end, previous_start = None, 0.0
    for a, b, name in top_level(spans[line[0]]):
        if name == PRESENT_JOB:
            for f, x, y in split(a, b):
                f["present"] += y - x
        if previous_end is not None and a > previous_end:
            i = bisect.bisect_right(calls, previous_start)
            call = calls[i] if i < len(calls) else a
            begun = bisect.bisect_left(calls, a)
            waiting = name in SUBMISSION_JOBS and (begun == 0 or reach[begun - 1] <= previous_end)
            since = previous_end if upper or waiting else max(previous_end, min(call, a))
            for f, x, y in split(previous_end, since):
                f["title"] += y - x
            at = since
            j = bisect.bisect_right(when, at) - 1
            while at < a:
                to = min(when[j + 1], a) if j + 1 < len(when) else a
                busy = min(count[j], 6) if j >= 0 else 0
                for f, x, y in split(at, to):
                    if busy:
                        f["busy"][busy] += y - x
                    else:
                        f["quiet"] += y - x
                at, j = to, j + 1
            # The list that ended last before the line went on (a guess when many threads are busy): how much of it
            # was left when the wait began.
            j = bisect.bisect_right(ends, a) - 1
            if a - since > 20 and j >= 0 and ends[j] > a - 200:
                left = sum(y - max(x, since) for x, y in runs[j] if y > since)
                late = min(runs[j][0][0], a) - since
                for f, _, _ in split(since, since + 1):
                    if left >= LONG_LEFT_US:
                        f["long"] += min(a - since, left)
                        f["long_cases"] += 1
                    if late > LATE_US:
                        f["late"] += late
                        f["late_cases"] += 1
                        f["late_idle"] += below_six(since, since + late)
                    if runs[j][0][0] > since and sum(y - x for x, y in runs[j]) >= 1_000:
                        f["again"] += a - since
        previous_end, previous_start = max(previous_end or b, b), a
    return frames


def q(values, p):
    v = sorted(values)
    return v[min(len(v) - 1, int(len(v) * p))] if v else 0.0


def waited(f):
    return sum(f["busy"].values())


def what_ifs(frames):
    cases = (
        ("as recorded", lambda f: 0.0),
        ("no wait at all", waited),
        ("list work 25 % less (wait taken as linear)", lambda f: 0.25 * waited(f)),
        ("any backlog split six ways", lambda f: sum(v * (1 - k / 6) for k, v in f["busy"].items())),
        ("8 threads with processors free for them", lambda f: 0.25 * f["busy"][6]),
        (f"lists with {LONG_LEFT_US / 1000:g} ms or more left not waited for", lambda f: f["long"]),
        ("the awaited list taken at once", lambda f: f["late"]),
    )
    for name, cut in cases:
        v = [f["interval"] - cut(f) for f in frames]
        print(f"    {name:48s} p50 {q(v, .5) / 1e3:6.2f}  p95 {q(v, .95) / 1e3:6.2f}  p99 {q(v, .99) / 1e3:6.2f}  "
              f"mean {sum(v) / len(v) / 1e3:6.2f}  over 50 ms: {sum(x > 50_000 for x in v)}")


def report(frames):
    holds = [f for f in frames if f["present"] >= PRESENT_HOLDS_US]
    free = [f for f in frames if f["present"] < PRESENT_HOLDS_US]
    for name, group in (("all", frames), ("present holds (10 ms or more in it)", holds), ("present does not hold", free)):
        if not group:
            continue
        m = len(group) * 1e3
        busy = collections.Counter()
        for f in group:
            busy.update(f["busy"])
        print(f"\n  {name} ({len(group)}), mean ms a frame: interval {sum(f['interval'] for f in group) / m:.1f}; title had "
              f"not submitted {sum(f['title'] for f in group) / m:.2f}; submitted, list threads translating "
              f"{sum(busy.values()) / m:.2f} (by threads busy {', '.join(f'{k}: {v / m:.2f}' for k, v in sorted(busy.items()))}); "
              f"submitted, none busy {sum(f['quiet'] for f in group) / m:.2f}")
        print(f"  by the run that ended last before the line went on (a guess): taken {LATE_US} us or more late "
              f"{sum(f['late_cases'] for f in group) / len(group):.2f} times a frame, {sum(f['late'] for f in group) / m:.2f} ms "
              f"({sum(f['late_idle'] for f in group) / m:.2f} of it with a list thread idle); {LONG_LEFT_US / 1000:g} ms or "
              f"more left {sum(f['long_cases'] for f in group) / len(group):.2f} times, {sum(f['long'] for f in group) / m:.2f} ms; "
              f"a list of 1 ms or more that began after the wait did (retranslations are among these) "
              f"{sum(f['again'] for f in group) / m:.2f} ms")
        for what, values in (("the wait for translation", [waited(f) for f in group]),
                             ("the longest run of one list that ends it", [f["longest"] for f in group])):
            print(f"  {what}, ms a frame: p50 {q(values, .5) / 1e3:.2f}, p90 {q(values, .9) / 1e3:.2f}, "
                  f"p95 {q(values, .95) / 1e3:.2f}, p99 {q(values, .99) / 1e3:.2f}, max {max(values) / 1e3:.1f}")
        print("  frame interval if that much of the wait were gone (bounds), ms")
        what_ifs(group)


def main():
    paths = sys.argv[1:]
    if not paths:
        sys.exit(__doc__)
    for reading, upper in (("dated", False), ("upper", True)):
        print(f"\n==== the wait, {reading} reading")
        frames = []
        for path in paths:
            more = frames_of(path, upper)
            print(f"  {os.path.basename(path)}: {len(more)} frames")
            frames += more
        if not frames:
            sys.exit("no frames with both the line and the list threads")
        report(frames)


if __name__ == "__main__":
    main()
