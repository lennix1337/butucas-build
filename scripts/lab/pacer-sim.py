"""The frame pacer's controller over recorded sessions, offline (crates/victory-gpu/src/pacer.rs: the
same rules; a value changed here goes there, and the other way round).

    python -B -I scripts/lab/pacer-sim.py <folder of captures> [name ...] [--sweep] [--clock 16.667]
                                          [--refresh 159 --refresh 60 ...]

Reads each `<capture>/game.log`'s "frame ends, qpc hz=" lines (release builds with
`VICTORY_FRAME_QPC=1` or the frame journal): the times the frames were ready as the layer took them.
Prints, per capture named (all of them pooled when none is), the frame times as ready and as the
pacer would show them: p50, p95, p99, the median change from one frame to the next, the frames over
50 ms and the delay added. These are the times of the `Present` calls. With `--refresh HZ` a second
table per rate says what a screen of fixed refresh shows of them: each present at the first tick at or
after it, and one overtaken before that tick never seen. Only frames of the world (1000 draws a frame or more) are counted; the
controller runs over all of them, menus, loads and freezes included.

What it takes for granted: that a hold changes no ready time, which is why the layer holds on a
thread and a queue of its own. It does not model the card's time to finish a frame after the
processor handed it over, the compositor, or a variable refresh (the layer's chain does not ask for
tearing, without which there is none).
"""

import argparse
import datetime
import math
import os
import re
import sys

# The controller's values, in milliseconds (pacer.rs).
VALUES = dict(history=12, gain=0.1, wanted=4.0, hold_most=0.5, ceil=48.0, learn=4, outlier=2.5,
              outliers=3, stall=100.0, capped=1.05)

ANSI = re.compile(r"\x1b\[[0-9;]*m")
ENDS = re.compile(r"frame ends, qpc hz=(\d+): ([\d ]+)")
DRAWS = re.compile(r"([\d.]+) draws/frame")


class Controller:
    """pacer.rs `Controller`, on milliseconds."""

    def __init__(self, v):
        self.v, self.history, self.ready_at, self.release, self.outliers = v, [], None, None, 0

    def ready(self, now, clock):
        v = self.v
        interval = None if self.ready_at is None else now - self.ready_at
        self.ready_at = now
        if interval is None:
            return now
        if interval >= v["stall"]:
            self.history, self.outliers = [], 0
            return now
        mean = sum(self.history) / len(self.history) if self.history else None
        if len(self.history) < v["learn"] or (mean is not None and interval < v["outlier"] * mean):
            self.history, self.outliers = (self.history + [interval])[-v["history"]:], 0
        else:
            self.outliers += 1
            if self.outliers == v["outliers"]:
                self.history, self.outliers = [interval], 0
        if not self.history or self.release is None:
            return now
        beat = sum(self.history) / len(self.history)
        if len(self.history) < v["learn"] or beat <= clock * v["capped"]:
            return now
        last, waited = self.release
        target = last + beat - v["gain"] * (waited - v["wanted"])
        target = min(max(target, 0.0), now + beat * v["hold_most"], last + v["ceil"])
        return max(target, now)

    def released(self, at):
        self.release = (at, at - self.ready_at)


def pace(ready, v, clock):
    """When each frame is shown: at the controller's time, or when the next one is ready."""
    c, shown = Controller(v), []
    for i, now in enumerate(ready):
        at = c.ready(now, clock)
        if i + 1 < len(ready):
            at = min(at, max(ready[i + 1], now))
        c.released(at)
        shown.append(at)
    return shown


def on_screen(presented, refresh):
    """(frame, time shown) of the frames a screen of fixed `refresh` shows, without tearing; every
    present as it is when `refresh` is None."""
    if not refresh:
        return list(enumerate(presented))
    period, seen, last = 1000.0 / refresh, [], None
    for i, at in enumerate(presented):
        tick = math.ceil(at / period)
        if tick == last:
            seen[-1] = (i, tick * period)
        else:
            seen.append((i, tick * period))
        last = tick
    return seen


def seconds(stamp):
    return datetime.datetime.fromisoformat(stamp.strip().rstrip("Z")[:26]).timestamp()


def read(log):
    """(ready times in ms, whether each frame is of the world)."""
    batches, rates = [], []
    with open(log, errors="replace") as f:
        for line in f:
            if "frame ends, qpc hz=" in line:
                line = ANSI.sub("", line)
                m = ENDS.search(line)
                if m:
                    batches.append((int(m[1]), [int(t) for t in m[2].split()], seconds(line[:27])))
            elif "draws/frame" in line:
                line = ANSI.sub("", line)
                m = DRAWS.search(line)
                if m:
                    rates.append((seconds(line[:27]), float(m[1])))
    ticks, ready, world = 0, [], []
    for hz, batch, said in batches:
        draws = min(rates, key=lambda r: abs(r[0] - said))[1] if rates else 0
        for t in batch:
            if t > ticks:
                ticks = t
                ready.append(t * 1000.0 / hz)
                world.append(draws >= 1000)
    return ready, world


def rank(values, p):
    return sorted(values)[(len(values) - 1) * p // 100] if values else 0.0


def figures(sessions, v, clock, paced, refresh=None):
    intervals, steps, waits = [], [], []
    # pacer.rs `cap`: the title's interval or the display's, the longer.
    cap = max(clock, 1000.0 / refresh) if refresh else clock
    for ready, world in sessions:
        seen = on_screen(pace(ready, v, cap) if paced else ready, refresh)
        got = [b - a for (_, a), (i, b) in zip(seen, seen[1:]) if world[i]]
        intervals += got
        steps += [abs(b - a) for a, b in zip(got, got[1:])]
        waits += [at - ready[i] for i, at in seen[1:] if world[i]]
    if not intervals:
        return None
    return dict(frames=len(intervals), mean=sum(intervals) / len(intervals), p50=rank(intervals, 50),
                p95=rank(intervals, 95), p99=rank(intervals, 99), step=rank(steps, 50),
                over50=sum(i > 50 for i in intervals), wait=sum(waits) / len(waits), wait95=rank(waits, 95),
                wait99=rank(waits, 99), waitmax=max(waits), over15=100.0 * sum(w > 15 for w in waits) / len(waits))


def row(name, f):
    return ("| {} | {} | {:.1f} | {:.1f} | {:.1f} | {:.1f} | {:.1f} | {} | {:.1f} | {:.1f} | {:.1f} | {:.1f} | {:.1f} |"
            .format(name, f["frames"], f["mean"], f["p50"], f["p95"], f["p99"], f["step"], f["over50"],
                    f["wait"], f["wait95"], f["wait99"], f["waitmax"], f["over15"]))


HEAD = ("| session | frames | mean ms | p50 | p95 | p99 | step p50 | over 50 ms | added mean | added p95 "
        "| added p99 | added max | % over 15 ms |\n|---|---|---|---|---|---|---|---|---|---|---|---|---|")


def table(named, clock, refresh=None):
    print(HEAD)
    for name, sessions in named:
        for paced, how in ((False, "as ready"), (True, "paced")):
            f = figures(sessions, VALUES, clock, paced, refresh)
            if f:
                print(row(f"{name}, {how}", f))


def sweep(sessions, clock):
    """The least added delay found for each p95 and step, over the history, the gain, the wanted
    wait and the most a hold takes of a beat."""
    found = []
    for history in (8, 12, 16, 32):
        for gain in (0.05, 0.1, 0.2, 0.35):
            for wanted in (0.0, 2.0, 4.0, 6.0, 8.0):
                for hold_most in (0.4, 0.5, 0.65):
                    v = dict(VALUES, history=history, gain=gain, wanted=wanted, hold_most=hold_most)
                    f = figures(sessions, v, clock, True)
                    found.append((f, (history, gain, wanted, hold_most)))
    print("| added mean at most | p95 | step p50 | added p95 | history, gain, wanted, hold |\n|---|---|---|---|---|")
    for limit in (3, 4, 5, 6, 7, 8, 10):
        within = [x for x in found if x[0]["wait"] <= limit]
        if within:
            f, v = min(within, key=lambda x: x[0]["p95"] + 0.3 * x[0]["step"])
            print(f"| {limit} ms | {f['p95']:.1f} | {f['step']:.1f} | {f['wait95']:.1f} | {v} |")


def main():
    args = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    args.add_argument("folder")
    args.add_argument("names", nargs="*")
    args.add_argument("--sweep", action="store_true")
    args.add_argument("--clock", type=float, default=16.667, help="the title's frame interval, ms")
    args.add_argument("--refresh", type=float, action="append", default=[],
                      help="also what a screen of this fixed refresh shows, Hz (may be given again)")
    a = args.parse_args()
    names = a.names or sorted(os.listdir(a.folder))
    sessions = []
    for name in names:
        log = os.path.join(a.folder, name, "game.log")
        if os.path.isfile(log):
            ready, world = read(log)
            if len(ready) > 600:
                sessions.append((name, (ready, world)))
    if not sessions:
        sys.exit("no session with frame ends found")
    everything = [s for _, s in sessions]
    named = [(n, [s]) for n, s in sessions] if a.names else []
    named.append((f"all {len(sessions)} pooled", everything))
    print("The times of the Present calls (the delay: ready to Present):")
    table(named, a.clock)
    for refresh in a.refresh:
        print(f"\nOn a screen of fixed {refresh:g} Hz (the delay: ready to screen):")
        table(named, a.clock, refresh)
    if a.sweep:
        print()
        sweep(everything, a.clock)


if __name__ == "__main__":
    main()
