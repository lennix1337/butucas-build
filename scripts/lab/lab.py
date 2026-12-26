#!/usr/bin/env python3
"""The lab: one command that tests a theory in the running game and says
whether the answer can be trusted.

    lab.py ab <name> --switch VICTORY_X [--resolution 0.3]   one game, the switch on and off in turn
    lab.py judge <run dir | game.log> [--switch VICTORY_X]    the verdict of an in-run A/B that exists
    lab.py pair --a <run>.. --b <run>.. --differ VICTORY_X    two sets of separate runs, checked and compared
    lab.py verify <run dir>                                   was this run what was asked for
    lab.py diff <run a> <run b>                               everything two runs differ in
    lab.py bless <run>                                        the run every later baseline is held against
    lab.py preflight [--switch ..] [--set K=V ..]             refuse a bad run before it starts (under 2 s)
    lab.py census [--last 150]                                where the minutes of past runs went
    lab.py frames                                             the recorded frames of victory replay, and how stale
    lab.py plan [--sd 1.4] [--resolution 0.3]                 how long a window a resolution needs

Every command ends with one verdict line and, with --json, one JSON object.
Exit code: 0 a valid answer, 1 void (the reason is in the line), 2 not run.

Why it is built this way (docs/lab.md has the numbers): a run of the game
costs some 100 s before the first measured frame, and two runs of the same
build differ by more than most theories are worth. So the game is started
once, the switch changes inside it every second or so in pairs drawn at
random (`VICTORY_AB=<s>r,..` of an `ab` build, `crates/victory-gpu/src/ab.rs`),
and the answer is the difference inside each pair, with its interval. What
cannot change in a running game (a set of replacement shaders, a build) is
compared as two sets of runs, and then the two sides' logs must differ in what
was declared and in nothing else: the game writes down every `VICTORY_*`
variable it has and every switch it read, and that is what is compared, not
what the command line asked for.

Nothing of a run is written into the repository: run folders stay under the
data folder, and this file only reads them. Standard library only.
"""
import argparse
import datetime
import json
import math
import os
import random
import re
import statistics
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.dirname(os.path.dirname(HERE))
PROFILE = os.environ.get('VICTORY_LAB_RUNS', r'D:\VIctory-data\profile')
LOCK = r'D:\VIctory-data\capture.lock'
# A world frame has thousands of draws, a menu or a loading screen a handful
# (capture.sh's WORLD_DRAWS).
WORLD_DRAWS = 1000
# The in-run A/B's noise floor (docs/measuring.md): a difference under it is no finding.
RESOLUTION = 0.3
# One turn of the capture's camera, seconds: frame times repeat with it, so a phase is a whole turn (docs/lab.md).
PHASE = 2.2
# How far the medians of two neighbouring phases of that length differ with nothing changed, ms (docs/lab.md).
PAIR_SD = 1.3
# This PC's settings of every lab run (paths, the console, the save): outside Git.
BASE = os.environ.get('VICTORY_LAB_BASE', r'D:\VIctory-data\lab\base.env')
# What a run the owner called good said of itself (`lab.py bless <run>`): every later baseline is held against it.
REFERENCE = os.environ.get('VICTORY_LAB_REFERENCE', os.path.join(os.path.dirname(BASE), 'reference.json'))
# What a base file may set besides VICTORY_* variables: capture.sh's own inputs.
BASE_ENV = ('SAVE_FROM', 'SAVE_TO', 'WORLD_DRAWS', 'CLEAN')

ANSI = re.compile(r'\x1b\[[0-9;]*m')
STAMP = re.compile(r'^(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(?:\.\d+)?)Z\s+(\w+)\s+([\w:]+):\s?(.*)$')
RATE = re.compile(r'([\d.]+) fps, ([\d.]+) ms/frame \(.*?(\d+) draws/frame(?:, ([\d.]+) dropped(?: without a host pipeline)?(?:,? \(?(\d+) (?:pipelines )?being made)?)?')
PHASE_LINE = re.compile(r'A/B phase (\d+) bits (\d+) on \[([^\]]*)\]: (\d+) frames, mean ([\d.]+) ms, median ([\d.]+), '
                        r'p90 ([\d.]+), p95 ([\d.]+), p99 ([\d.]+), ([\d.]+) draws a frame(?:, cpu ms a frame ([^;]*))?')
PHASE_FRAMES = re.compile(r'A/B frames (\d+) bits (\d+): ([\d. ]*)')
ENV_NAME = re.compile(r'(?:^| )(VICTORY_[A-Z0-9_]+)=')
# `pipeline/replace.rs`: how many replacement programs a run had and from where (the executable's pack, by its
# digest, or a folder), and the line of an executable built without them, whose mark preflight reads in its bytes.
REPLACED = re.compile(r'shader replacements \(([^)]*)\): installed (\d+) (?:files|programs)(?: from (.*))?')
NO_PACK = 'this executable holds no replacement programs'
NO_PACK_MARK = 'replacement pack none'

# Variables that are a run's own paths and probes: never a difference between two sides.
VOLATILE = {
    'VICTORY_DATA_DIR', 'VICTORY_LOG', 'VICTORY_LOG_FILE', 'VICTORY_LOG_WINDOW', 'VICTORY_RUNNER', 'VICTORY_KEYS',
    'VICTORY_CAPTURE_CAMERA_TRIGGER', 'VICTORY_FLIGHT_DUMP_AT', 'VICTORY_HITCH_GAMEPLAY_MARKER',
    'VICTORY_PRELOAD_READY_RECEIPT', 'VICTORY_TIMELINE', 'VICTORY_PRESENT_LOG', 'VICTORY_CAPTION',
    'VICTORY_AB', 'VICTORY_AB_FRAMES', 'VICTORY_FRAME_TIMES', 'VICTORY_FRAME_QPC',
}
# Requests whose answer only a diagnostics build gives (the card's time per command is printed by its
# meter line; the frame recorder is compiled into it alone): any other build comes back with nothing.
NEEDS_DIAGNOSTICS = ('VICTORY_GPU_TIMING', 'VICTORY_GPU_TIMING_LITE', 'VICTORY_GPU_TIMING_LISTS', 'VICTORY_RECORD')


def epoch(text):
    return datetime.datetime.fromisoformat(text + '+00:00').timestamp()


def pct(values, q):
    """The frame meter's own percentile (`ab.rs` `summary`): the value at index n*q."""
    if not values:
        return float('nan')
    s = sorted(values)
    return s[min(len(s) - 1, int(len(s) * q))]


class Log:
    """What one game log says, read in one pass."""

    def __init__(self, path):
        self.path = path
        self.env, self.switches, self.facts = {}, {}, {}
        self.rates, self.phases, self.phase_frames = [], [], {}
        self.batches, self.anchors = [], []
        self.first = self.last = None
        self.camera = self.lost = self.recorded = None
        self.replaced = None
        self.errors = 0
        try:
            with open(path, 'rb') as f:
                text = ANSI.sub('', f.read().decode('utf-8', 'replace'))
        except OSError:
            self.missing = True
            return
        self.missing = False
        started = False
        for line in text.splitlines():
            m = STAMP.match(line)
            if not m:
                r = REPLACED.search(line)
                if r:
                    self.replaced = (r.group(1), int(r.group(2)), (r.group(3) or '').strip())
                elif NO_PACK in line:
                    self.replaced = ('no pack in the executable', 0, '')
                if not started:
                    self._fact(line)
                continue
            at, level, target, rest = epoch(m.group(1)), m.group(2), m.group(3), m.group(4)
            self.first = self.first or at
            self.last = at
            if level == 'ERROR':
                self.errors += 1
                if self.lost is None and ('0x887a' in rest.lower() or 'device-removed' in rest or 'Aftermath: the card' in rest):
                    self.lost = at
            if target.endswith('::frames') or target.endswith('meter_window'):
                r = RATE.search(rest)
                if r and (target.endswith('::frames') or not self.rates or self.rates[-1][0] != round(at)):
                    started = True
                    self.rates.append((at, float(r.group(1)), int(r.group(3)), float(r.group(4) or 0), int(r.group(5) or 0)))
                    continue
                p = PHASE_LINE.search(rest)
                if p:
                    g = p.groups()
                    cpu = (g[10] or '').split()
                    self.phases.append({'at': at, 'n': int(g[0]), 'bits': int(g[1]), 'on': g[2].split(), 'frames': int(g[3]),
                                        'mean': float(g[4]), 'p50': float(g[5]), 'p90': float(g[6]), 'p95': float(g[7]),
                                        'p99': float(g[8]), 'draws': float(g[9]),
                                        'cpu': {k: float(v) for k, v in zip(cpu[::2], cpu[1::2])}})
                    continue
                p = PHASE_FRAMES.search(rest)
                if p:
                    self.phase_frames[int(p.group(1))] = [float(v) for v in p.group(3).split()]
                    continue
                if rest.startswith('frame ends, qpc hz='):
                    head, _, ticks = rest.partition(': ')
                    self.batches.append((int(head.rsplit('=', 1)[1]), [int(t) for t in ticks.split()]))
                elif rest.startswith('frame qpc utc anchor:'):
                    a = dict(kv.split('=') for kv in rest.split(': ', 1)[1].split())
                    self.anchors.append((int(a['unix_ns']) / 1e9, (int(a['qpc_lo']) + int(a['qpc_hi'])) / 2, int(a['hz'])))
            elif target.endswith('::flight'):
                if 'VICTORY variables set in this process:' in rest:
                    body = rest.split('VICTORY variables set in this process:', 1)[1]
                    names = list(ENV_NAME.finditer(body))
                    for i, n in enumerate(names):
                        end = names[i + 1].start() if i + 1 < len(names) else len(body)
                        self.env[n.group(1)] = body[n.end():end].strip()
                elif 'switches read so far:' in rest:
                    read = {}
                    for kv in rest.split('switches read so far:', 1)[1].split():
                        k, _, v = kv.partition('=')
                        read.setdefault(k, set()).add(v)
                    self.switches = {k: '+'.join(sorted(v)) for k, v in read.items()}
            elif 'capture camera trigger activated' in rest:
                self.camera = at
            elif 'frame recorder: the frame is captured' in rest:
                self.recorded = at

    def _fact(self, line):
        """A line of the start (hooks installed, the console, the display): `key value`."""
        line = line.rstrip()
        m = re.match(r'^([A-Za-z_][\w \(\)]*?)(?::\s+|\s{2,})(\S.*)$', line)
        if not m or m.group(1) in ('mapped at', 'title dll', 'memory', 'victory', 'title', 'build'):
            return
        key = m.group(1)
        value = re.sub(r'0x[0-9a-fA-F]+', '0x..', m.group(2))
        value = re.sub(r'[A-Za-z]:\\[^ ,;)]*', '<path>', value)
        # The periodic lines of the same heads (counts so far) are no fact of the start.
        if any(w in value for w in ('since the start', 'last minute', ' live;', 'large buffers')):
            return
        self.facts.setdefault(key, value)

    def world_at(self):
        """When the second world line in a row was written: the world is in."""
        run = 0
        for at, _, draws, _, _ in self.rates:
            run = run + 1 if draws >= WORLD_DRAWS else 0
            if run >= 2:
                return at
        return None

    def frames_between(self, start, end):
        """Frame times (ms) whose end falls in [start, end), from the QPC ticks when the log has them."""
        if not self.batches or not self.anchors:
            return None
        utc, qpc, hz = self.anchors[len(self.anchors) // 2]
        out = []
        for hz_b, ticks in self.batches:
            for a, b in zip(ticks, ticks[1:]):
                at = utc + (b - qpc) / hz
                if start <= at < end:
                    out.append((b - a) * 1000.0 / hz_b)
        return out


# --- one run folder ------------------------------------------------------------------------

def read_text(path):
    try:
        with open(path, encoding='utf-8', errors='replace') as f:
            return f.read()
    except OSError:
        return None


def mtime(path):
    try:
        return os.path.getmtime(path)
    except OSError:
        return None


class Run:
    def __init__(self, folder):
        self.dir = folder.rstrip('\\/')
        self.name = os.path.basename(self.dir)
        j = lambda n: os.path.join(self.dir, n)
        self.requested = [l.strip() for l in (read_text(j('requested-settings.txt')) or '').splitlines() if '=' in l]
        self.mode = dict(l.split('=', 1) for l in (read_text(j('capture-mode.txt')) or '').split() if '=' in l)
        self.asked = mtime(j('requested-settings.txt'))
        t0 = (read_text(j('t0')) or '').strip()
        self.t0 = float(t0) if t0.isdigit() else None
        w = (read_text(j('window')) or '').split()
        self.window = (float(w[0]), float(w[1])) if len(w) == 2 else None
        g = (read_text(j('gameplay-start-ns')) or '').strip()
        self.gameplay = int(g) / 1e9 if g.isdigit() else None
        c = (read_text(j('camera-start-unix')) or '').strip()
        self.camera = float(c) if c.isdigit() else None
        self.sha = (read_text(j('binary-sha256.txt')) or ' ').split(' ')[0]
        self.report = os.path.exists(j('report.md'))
        self.out = read_text(j('capture.out')) or ''
        self.ended = max([m for m in map(mtime, map(j, ('report.md', 'game.log', 'mem.txt', 'flight-copy-status.json', 'errors.json'))) if m] or [0]) or None
        self._log = None

    @property
    def log(self):
        if self._log is None:
            self._log = Log(os.path.join(self.dir, 'game.log'))
        return self._log

    def paging(self):
        """(pages read a second at most, MiB available at least) inside the window."""
        text = read_text(os.path.join(self.dir, 'paging.csv'))
        rows = [l.replace('"', '').split(',') for l in (text or '').splitlines()[2:]]
        rows = [(float(r[1]), float(r[2])) for r in rows if len(r) >= 3 and r[1].strip() and r[2].strip()]
        return (max(r[0] for r in rows), min(r[1] for r in rows)) if rows else None

    def requested_map(self):
        asked, twice = {}, []
        for item in self.requested:
            k, v = item.split('=', 1)
            if k in asked and asked[k] != v:
                twice.append(k)
            asked[k] = v
        return asked, twice

    def window_frames(self):
        if not self.window:
            return None
        return self.log.frames_between(*self.window)


def checks(run, expect=(), forbid=(), allow_empty_replace=False):
    """Why this run cannot be used, as a list of sentences (empty: it can)."""
    bad = []
    log = run.log
    if run.t0 is None:
        return ['the game was never started (stopped while it waited, or refused before the launch)']
    if log.missing or log.first is None:
        return ['no game log: the game did not start (a worktree without local.cmd, or a missing executable)']
    world = log.world_at()
    if log.lost is not None:
        bad.append('the card was lost %d s after the start' % (log.lost - run.t0))
    if world is None:
        bad.append('the world was never reached (%d s of log; last frame line: %s draws a frame)'
                   % ((log.last or run.t0) - run.t0, log.rates[-1][2] if log.rates else 'none'))
    elif run.window is None:
        bad.append('the world was reached but no window was measured (stopped in the settle%s)'
                   % ('' if run.camera or log.camera else '; the camera trigger was never acknowledged'))
    asked, twice = run.requested_map()
    for k in twice:
        bad.append('%s was asked for twice with different values; the last one, %s, was used' % (k, asked[k]))
    if log.env:
        for k, v in asked.items():
            if not k.startswith('VICTORY_') or k in ('VICTORY_LOG', 'VICTORY_LOG_FILE'):
                continue
            got = log.env.get(k)
            if got is None:
                bad.append('%s=%s was asked for and is not set in the process' % (k, v))
            elif got != v[:80]:
                bad.append('%s=%s was asked for; the process has %s' % (k, v, got))
    elif world is not None:
        bad.append('the log has no list of the process\'s variables (victory_gpu::flight=info is filtered out): nothing confirms the settings')
    profile = run.mode.get('profile', '')
    if profile in ('release', 'quick'):
        for k in NEEDS_DIAGNOSTICS:
            if k in log.env or k in asked:
                bad.append('%s gives its answer in a diagnostics build only; this is %s' % (k, profile))
    if log.replaced is not None and log.replaced[1] == 0 and not allow_empty_replace:
        bad.append('a replacement set was asked for (%s) and 0 programs were installed' % log.replaced[0])
    if run.window and world is not None:
        a, b = run.window
        inside = [r for r in log.rates if a - 5 <= r[0] <= b + 5]
        if any(r[2] < WORLD_DRAWS for r in inside):
            bad.append('the window left the world (a frame line with under %d draws a frame inside it)' % WORLD_DRAWS)
        if any(r[4] > 0 for r in inside):
            bad.append('pipelines were still being made inside the window (a cold start: do not measure with PRELOAD=0)')
        page = run.paging()
        if page and page[1] < 3072:
            bad.append('under 3 GiB of RAM free in the window (%d MiB): the layer pages' % page[1])
        frames = run.window_frames()
        if frames is not None and len(frames) < 100:
            bad.append('only %d frames in the window: percentiles of so few say nothing' % len(frames))
    text = None
    for pattern in list(expect) + list(forbid):
        if text is None:
            text = ANSI.sub('', read_text(log.path) or '')
        found = re.search(pattern, text) is not None
        if pattern in expect and not found:
            bad.append('expected and not in the log: /%s/' % pattern)
        if pattern in forbid and found:
            bad.append('forbidden and in the log: /%s/' % pattern)
    return bad


def fingerprint(run):
    """What the process itself said it was: variables, switches as read, the lines of the start."""
    log = run.log
    fp = {}
    for k, v in log.env.items():
        if k not in VOLATILE:
            fp['env ' + k] = v
    for k, v in log.switches.items():
        if k not in VOLATILE:
            fp['switch ' + k] = v
    for k, v in log.facts.items():
        fp['start ' + k] = v
    if log.replaced is not None:
        fp['start shader replacements'] = '%d programs from %s (%s)' % (log.replaced[1], log.replaced[2] or 'nowhere', log.replaced[0])
    fp['build'] = run.sha
    return fp


def differences(a, b):
    """What two runs differ in. A switch is read when its code first runs, so one that only
    the longer run had come to is no difference; a variable or a line of the start that one side lacks is."""
    fa, fb = fingerprint(a), fingerprint(b)
    out = []
    for k in sorted(set(fa) | set(fb)):
        if fa.get(k) == fb.get(k) or (k.startswith('switch ') and (k not in fa or k not in fb)):
            continue
        out.append((k, fa.get(k, '-'), fb.get(k, '-')))
    return out


def against_reference(run, declared, path=None):
    """Sentences for what the baseline of this run differs in from the blessed run, beyond what was declared.

    This is what tells a baseline that is not one: a variable a launcher dropped, a default that
    changed, a hook that was not installed. It reads what the process said, so a pass the code
    leaves out without a line or a switch of its own is not seen (docs/lab.md, "What it cannot see")."""
    path = path or REFERENCE
    text = read_text(path)
    if text is None:
        return None
    ref = json.loads(text)
    theirs, mine = ref['fingerprint'], fingerprint(run)
    out = []
    for k in sorted(set(theirs) | set(mine)):
        if k == 'build' or theirs.get(k) == mine.get(k) or explained(k, declared):
            continue
        if k.startswith('switch ') and (k not in theirs or k not in mine):
            continue
        out.append('the baseline is not the blessed one (%s): %s is %s there and %s here' % (ref.get('run', '?'), k, str(theirs.get(k, '-'))[:50], str(mine.get(k, '-'))[:50]))
    return out


def explained(key, declared):
    """Whether a difference is one that was declared (or its plain consequence: the line that names the switch)."""
    kind, _, name = key.partition(' ')
    if kind == 'build':
        return 'build' in declared
    for d in declared:
        if d == 'build':
            continue
        stem = d[:-4] if d.endswith('_DIR') else d
        if name == d or name == stem or (kind == 'start' and stem[len('VICTORY_'):].lower().replace('_', ' ') in name.lower()):
            return True
    return False


# --- statistics ------------------------------------------------------------------------------

def trimmed(values):
    """The mean without the tenth at each end: steadier than the median, deaf to a hitch."""
    s = sorted(values)
    k = len(s) // 10
    return statistics.mean(s[k:len(s) - k])


def interval(values, stat=statistics.mean, rounds=2000, seed=1):
    """A 95 % bootstrap interval of `stat` over `values`."""
    if len(values) < 3:
        return (float('nan'), float('nan'))
    rng = random.Random(seed)
    n = len(values)
    got = sorted(stat([values[rng.randrange(n)] for _ in range(n)]) for _ in range(rounds))
    return got[int(rounds * 0.025)], got[int(rounds * 0.975) - 1]


def pooled_interval(pairs, q, rounds=1000, seed=1):
    """The difference of a percentile of all frames, on minus off, and its interval by resampling whole pairs."""
    def diff(chosen):
        off = [v for p in chosen for v in p[0]]
        on = [v for p in chosen for v in p[1]]
        return pct(on, q) - pct(off, q)
    rng = random.Random(seed)
    n = len(pairs)
    got = sorted(diff([pairs[rng.randrange(n)] for _ in range(n)]) for _ in range(rounds))
    return diff(pairs), got[int(rounds * 0.025)], got[int(rounds * 0.975) - 1]


def call(delta, lo, hi, resolution):
    if math.isnan(lo):
        return 'INCONCLUSIVE'
    if hi < 0 and delta <= -resolution:
        return 'FASTER'
    if lo > 0 and delta >= resolution:
        return 'SLOWER'
    if -resolution <= lo and hi <= resolution:
        return 'FLAT'
    return 'INCONCLUSIVE'


def pairs_needed(sd, resolution):
    """Pairs for a 95 % interval of half-width `resolution` when one pair's difference has this spread."""
    return max(8, math.ceil((1.96 * sd / resolution) ** 2))


def judge_ab(log, switch=None, skip=2, after=None, resolution=RESOLUTION, same_work=True):
    """The verdict of an in-run A/B: phases 2k and 2k+1 are a pair, one of them with the switch on."""
    phases = {p['n']: p for p in log.phases}
    if not phases:
        return {'valid': False, 'why': ['the log has no "A/B phase" line: the build has no `ab` feature, VICTORY_AB was not set, or it named a switch that cannot change in a run']}
    names = set()
    for p in phases.values():
        names.update(p['on'])
    if switch is None:
        if len(names) != 1:
            return {'valid': False, 'why': ['%d switches changed in this run (%s): name one with --switch' % (len(names), ' '.join(sorted(names)))]}
        switch = next(iter(names))
    elif not any(switch in n.split('+') for n in names):
        return {'valid': False, 'why': ['%s never changed in this run (changed: %s)' % (switch, ' '.join(sorted(names)) or 'nothing')]}
    label = next(n for n in names if switch in n.split('+'))
    have_frames = bool(log.phase_frames)
    pairs, medians, p95s, draws, used = [], [], [], [], 0
    cpu = {}
    for n in sorted(phases):
        if n % 2 or n < skip or n + 1 not in phases:
            continue
        a, b = phases[n], phases[n + 1]
        if after is not None and a['at'] < after:
            continue
        if (label in a['on']) == (label in b['on']):
            continue
        if min(a['draws'], b['draws']) < WORLD_DRAWS or min(a['frames'], b['frames']) < 8:
            continue
        off, on = (a, b) if label in b['on'] else (b, a)
        used += 1
        medians.append(on['p50'] - off['p50'])
        p95s.append(on['p95'] - off['p95'])
        draws.append((off['draws'], on['draws']))
        for group in set(off['cpu']) & set(on['cpu']):
            cpu.setdefault(group, []).append(on['cpu'][group] - off['cpu'][group])
        if have_frames and off['n'] in log.phase_frames and on['n'] in log.phase_frames:
            pairs.append((log.phase_frames[off['n']], log.phase_frames[on['n']]))
    why = []
    if used < 8:
        why.append('only %d usable pairs of phases in the world after the camera turned (8 at least)' % used)
        return {'valid': False, 'why': why, 'switch': switch, 'pairs': used}
    result = {'switch': switch, 'pairs': used, 'resolution_ms': resolution}
    d50 = statistics.mean(medians)
    lo, hi = interval(medians)
    sd = statistics.stdev(medians)
    result['p50'] = {'delta_ms': round(d50, 3), 'ci95': [round(lo, 3), round(hi, 3)], 'verdict': call(d50, lo, hi, resolution)}
    result['pair_sd_ms'] = round(sd, 3)
    result['sign'] = '%d of %d pairs faster with it on' % (sum(1 for d in medians if d < 0), used)
    if cpu:
        # The threads' own cycles: far steadier than the frame, and they say where a cut landed.
        result['cpu_ms_a_frame'] = {}
        for group, d in sorted(cpu.items()):
            lo, hi = interval(d)
            result['cpu_ms_a_frame'][group] = {'delta_ms': round(statistics.mean(d), 3), 'ci95': [round(lo, 3), round(hi, 3)]}
    if len(pairs) == used:
        typical = [trimmed(on) - trimmed(off) for off, on in pairs]
        lo, hi = interval(typical)
        result['typical'] = {'delta_ms': round(statistics.mean(typical), 3), 'ci95': [round(lo, 3), round(hi, 3)],
                             'verdict': call(statistics.mean(typical), lo, hi, resolution), 'from': 'the mean without the tenth at each end'}
        # One interval in twenty leaves 0 out with nothing changed (60 made-up runs: 4 for the median, 5 for
        # this mean). A finding is called only when both measures of the middle say it.
        if result['p50']['verdict'] in ('FASTER', 'SLOWER') and result['typical']['verdict'] != result['p50']['verdict']:
            result['p50']['verdict'] = 'INCONCLUSIVE'
            result['p50']['note'] = 'the median and the trimmed mean do not agree'
        for name, q in (('p95', 0.95), ('p99', 0.99)):
            d, lo, hi = pooled_interval(pairs, q)
            result[name] = {'delta_ms': round(d, 3), 'ci95': [round(lo, 3), round(hi, 3)], 'verdict': call(d, lo, hi, resolution),
                            'from': 'all frames of each side, pairs resampled'}
        result['frames'] = [sum(len(p[0]) for p in pairs), sum(len(p[1]) for p in pairs)]
    else:
        d = statistics.mean(p95s)
        lo, hi = interval(p95s)
        result['p95'] = {'delta_ms': round(d, 3), 'ci95': [round(lo, 3), round(hi, 3)], 'verdict': call(d, lo, hi, resolution),
                         'from': 'the p95 of each phase (a second of frames: coarse); set VICTORY_AB_FRAMES=1 for all frames'}
        result['p99'] = None
    off_draws = statistics.mean(d[0] for d in draws)
    on_draws = statistics.mean(d[1] for d in draws)
    result['draws_a_frame'] = [round(off_draws), round(on_draws)]
    if same_work and abs(on_draws - off_draws) > 0.03 * off_draws:
        why.append('the two sides did not draw the same: %.0f draws a frame off, %.0f on (a pass missing on one side? --work-may-differ if that is the theory)' % (off_draws, on_draws))
    half = (result['p50']['ci95'][1] - result['p50']['ci95'][0]) / 2
    if result['p50']['verdict'] == 'INCONCLUSIVE':
        most = max(abs(result['p50']['ci95'][0]), abs(result['p50']['ci95'][1]))
        result['more'] = 'whatever it does to the median is under %.2f ms; the interval is +-%.2f, and %d pairs would give +-%.2f' % (
            most, half, pairs_needed(sd, resolution), resolution)
    result['valid'] = not why
    result['why'] = why
    return result


def judge_sets(a_runs, b_runs, resolution):
    """Two sets of separate runs: the difference of the runs' medians, by resampling runs."""
    out = {}
    for name, q in (('p50', 0.5), ('p95', 0.95), ('p99', 0.99)):
        a = [pct(r.window_frames(), q) for r in a_runs]
        b = [pct(r.window_frames(), q) for r in b_runs]
        delta = statistics.median(b) - statistics.median(a)
        rng = random.Random(1)
        got = sorted(statistics.median([b[rng.randrange(len(b))] for _ in b]) - statistics.median([a[rng.randrange(len(a))] for _ in a])
                     for _ in range(2000))
        lo, hi = got[50], got[1949]
        spread = max(max(a) - min(a), max(b) - min(b))
        out[name] = {'a_ms': [round(v, 2) for v in a], 'b_ms': [round(v, 2) for v in b], 'delta_ms': round(delta, 3),
                     'ci95': [round(lo, 3), round(hi, 3)], 'run_to_run_spread_ms': round(spread, 2),
                     'verdict': call(delta, lo, hi, resolution) if min(len(a), len(b)) >= 3 else 'INCONCLUSIVE'}
    return out


# --- output ----------------------------------------------------------------------------------

def finish(args, kind, result):
    valid = result.get('valid', False)
    if valid:
        p = result.get('p50')
        if p:
            line = '%s %s: p50 %+.2f ms [%+.2f, %+.2f]' % (p['verdict'], result.get('switch', result.get('differ', '')), p['delta_ms'], *p['ci95'])
            for name in ('p95', 'p99'):
                q = result.get(name)
                if q:
                    line += ', %s %+.2f [%+.2f, %+.2f]' % (name, q['delta_ms'], *q['ci95'])
            line += ' (on minus off; %s)' % (('%d pairs' % result['pairs']) if 'pairs' in result else result.get('n', ''))
            if result.get('more'):
                line += '; ' + result['more']
        else:
            line = result.get('line', 'ok')
        print('LAB %s VALID %s' % (kind, line))
    else:
        print('LAB %s VOID %s' % (kind, '; '.join(result.get('why') or ['no reason given'])))
    if getattr(args, 'json', False):
        print(json.dumps(result, indent=1, sort_keys=True, default=str))
    sys.exit(0 if valid else result.get('exit', 1))


def resolve(name):
    """A run folder from a path, a full name or the start of a name (the newest that matches)."""
    if os.path.isdir(name):
        return name
    try:
        found = sorted((d for d in os.listdir(PROFILE) if d.startswith(name)), key=lambda d: mtime(os.path.join(PROFILE, d)) or 0)
    except OSError:
        found = []
    if not found:
        print('LAB VOID no run folder %s (looked in %s)' % (name, PROFILE))
        sys.exit(2)
    return os.path.join(PROFILE, found[-1])


# --- commands --------------------------------------------------------------------------------

def cmd_verify(args):
    run = Run(resolve(args.run))
    bad = checks(run, args.expect, args.forbid, args.allow_empty_replace)
    drift = against_reference(run, set(args.differ)) if not bad and not args.no_reference else []
    bad += drift or []
    frames = run.window_frames() if not bad else None
    result = {'run': run.name, 'reference': 'none blessed' if drift is None else REFERENCE, 'valid': not bad, 'why': bad, 'build_sha256': run.sha, 'profile': run.mode.get('profile')}
    if frames:
        result.update(frames=len(frames), p50_ms=round(pct(frames, 0.5), 2), p95_ms=round(pct(frames, 0.95), 2), p99_ms=round(pct(frames, 0.99), 2))
        result['line'] = '%s: %d frames, p50 %.1f p95 %.1f p99 %.1f ms; settings confirmed in the process' % (
            run.name, len(frames), result['p50_ms'], result['p95_ms'], result['p99_ms'])
    else:
        result['line'] = '%s: settings confirmed in the process' % run.name
    finish(args, 'verify', result)


def cmd_bless(args):
    run = Run(resolve(args.run))
    bad = checks(run)
    if not bad:
        os.makedirs(os.path.dirname(REFERENCE), exist_ok=True)
        with open(REFERENCE, 'w', encoding='utf-8') as f:
            json.dump({'run': run.name, 'blessed': time.strftime('%Y-%m-%d %H:%M'), 'fingerprint': fingerprint(run)}, f, indent=1, sort_keys=True)
    finish(args, 'bless', {'valid': not bad, 'why': bad, 'line': '%s is the reference now (%s)' % (run.name, REFERENCE)})


def cmd_diff(args):
    a, b = Run(resolve(args.a)), Run(resolve(args.b))
    d = differences(a, b)
    for k, x, y in d:
        print('%-52s %s  |  %s' % (k, x[:60], y[:60]))
    finish(args, 'diff', {'valid': True, 'differences': d, 'line': '%d differences between %s and %s' % (len(d), a.name, b.name)})


def cmd_pair(args):
    a_runs = [Run(resolve(n)) for n in args.a]
    b_runs = [Run(resolve(n)) for n in args.b]
    why = []
    for r in a_runs + b_runs:
        why += ['%s: %s' % (r.name, w) for w in checks(r, args.expect, args.forbid, args.allow_empty_replace)]
    if not why:
        declared = set(args.differ)
        # Inside a side nothing may differ; between the sides, only what was declared.
        for side, runs in (('a', a_runs), ('b', b_runs)):
            for r in runs[1:]:
                for k, x, y in differences(runs[0], r):
                    why.append('side %s is not one configuration: %s is %s in %s and %s in %s' % (side, k, x[:40], runs[0].name, y[:40], r.name))
        seen = set()
        for k, x, y in differences(a_runs[0], b_runs[0]):
            kind, _, name = k.partition(' ')
            seen.add(name if kind != 'build' else 'build')
            if not explained(k, declared):
                why.append('the sides differ in what was not declared: %s is %s in a and %s in b' % (k, x[:50], y[:50]))
        for d in declared:
            if d not in seen and not any(s.startswith(d[:-4] if d.endswith('_DIR') else d) for s in seen):
                why.append('%s was declared as the difference and is the same on both sides' % d)
        if not args.no_reference:
            drift = against_reference(a_runs[0], declared)
            why += drift or []
        da = [statistics.mean(x[2] for x in r.log.rates if r.window[0] - 5 <= x[0] <= r.window[1] + 5) for r in a_runs]
        db = [statistics.mean(x[2] for x in r.log.rates if r.window[0] - 5 <= x[0] <= r.window[1] + 5) for r in b_runs]
        if not args.work_may_differ and abs(statistics.mean(da) - statistics.mean(db)) > 0.03 * statistics.mean(da):
            why.append('the sides did not draw the same: %.0f draws a frame in a, %.0f in b (--work-may-differ if that is the theory)'
                       % (statistics.mean(da), statistics.mean(db)))
    result = {'valid': not why, 'why': why, 'differ': ' '.join(args.differ), 'a': [r.name for r in a_runs], 'b': [r.name for r in b_runs],
              'n': '%d and %d runs' % (len(a_runs), len(b_runs))}
    if not why:
        result.update(judge_sets(a_runs, b_runs, args.resolution))
        if min(len(a_runs), len(b_runs)) < 3:
            result['more'] = 'under 3 runs a side: no interval can be given; an in-run A/B (lab.py ab) needs one run'
    finish(args, 'pair', result)


def cmd_judge(args):
    path = args.run if os.path.isfile(args.run) else os.path.join(resolve(args.run), 'game.log')
    log = Log(path)
    if log.missing:
        finish(args, 'ab', {'valid': False, 'why': ['no log at %s' % path], 'exit': 2})
    after = log.camera if (log.camera and not args.from_start) else None
    result = judge_ab(log, args.switch, args.skip, after, args.resolution, not args.work_may_differ)
    result['log'] = path
    if os.path.isdir(os.path.dirname(path)) and os.path.exists(os.path.join(os.path.dirname(path), 't0')):
        run = Run(os.path.dirname(path))
        # The window and its gates are capture.sh's; the phases are the measure here.
        extra = [w for w in checks(run, args.expect, args.forbid, args.allow_empty_replace) if 'frames in the window' not in w]
        if not extra and not args.no_reference:
            names = {n for p in log.phases for label in p['on'] for n in label.split('+')}
            extra += against_reference(run, names) or []
        result['why'] = result.get('why', []) + extra
        result['valid'] = result.get('valid', False) and not extra
    if log.switches and args.switch and log.switches.get(args.switch, 'ab') != 'ab' and 'ab' not in log.switches.get(args.switch, 'ab'):
        result['why'] = result.get('why', []) + ['%s was read once as %s: its phases changed nothing' % (args.switch, log.switches[args.switch])]
        result['valid'] = False
    finish(args, 'ab', result)


def live_switches():
    """The switches a running game can change: those read through the macros that ask `VICTORY_AB` (`switch.rs`)."""
    pattern = re.compile(r'(?:toggled|toggled_off|asked_for)!\(\s*"(VICTORY_[A-Z0-9_]+)"|ab::(?:pick|bit)\(\s*"(VICTORY_[A-Z0-9_]+)"')
    live, known = set(), set()
    name = re.compile(r'"(VICTORY_[A-Z0-9_]+)"')
    for top in ('crates', 'apps'):
        for folder, _, files in os.walk(os.path.join(REPO, top)):
            for f in files:
                if f.endswith('.rs'):
                    text = read_text(os.path.join(folder, f)) or ''
                    if 'VICTORY_' not in text:
                        continue
                    known.update(name.findall(text))
                    live.update(a or b for a, b in pattern.findall(text))
    return live, known


def exe_path(profile):
    target = os.environ.get('CARGO_TARGET_DIR') or os.path.join(REPO, 'target')
    return os.path.join(target, profile, 'victory.exe')


def exe_has(path, needles):
    """Which of the byte strings the executable holds (one read, some 30 MB)."""
    with open(path, 'rb') as f:
        data = f.read()
    return {n: (n.encode() in data) for n in needles}


def pack_folder():
    """The replacement programs' folder, as scripts/pgo.sh finds it."""
    data = os.environ.get('VICTORY_DATA_DIR') or r'D:\VIctory-data\data'
    return os.environ.get('VICTORY_REPLACE_PACK_DIR') or os.path.join(os.path.dirname(data.rstrip('\\/')), 'shaders-replace', 'out')


def newer_source(built, packed):
    """A file the executable is built from that is newer than it, or None: the sources, the title files it
    embeds and, when it holds a pack, the folder of the replacement programs."""
    def inputs():
        for top in ('crates', 'apps'):
            for folder, _, files in os.walk(os.path.join(REPO, top)):
                yield from (os.path.join(folder, f) for f in files if f.endswith('.rs'))
        yield from (os.path.join(REPO, f) for f in ('title.toml', 'bcpack-tables.bin'))
        for root in [os.path.join(REPO, 'compat')] + ([pack_folder()] if packed else []):
            for folder, _, files in os.walk(root):
                yield folder
                yield from (os.path.join(folder, f) for f in files)
    return next((p for p in inputs() if os.path.exists(p) and os.path.getmtime(p) > built), None)


def preflight(profile, switches, settings, want_ab, want_diag=False, allow_empty_replace=False):
    """Reasons not to start (empty: start). No process is started, nothing is written."""
    bad = []
    if not os.path.exists(os.path.join(REPO, 'local.cmd')):
        bad.append('this checkout has no local.cmd (this PC\'s paths): copy it from the main checkout, or every run fails')
    exe = exe_path(profile)
    if not os.path.exists(exe):
        bad.append('no %s: build it first (docs/lab.md has the command)' % exe)
    else:
        has = exe_has(exe, ['A/B phase', 'A/B frames', 'this build has no DLSS', 'frame recorder: the frame is captured', NO_PACK_MARK])
        newer = newer_source(os.path.getmtime(exe), not has[NO_PACK_MARK])
        if newer:
            # (the pack's folder may lie on another drive, where there is no relative path)
            bad.append('%s is older than %s: rebuild, or the run measures the old build' % (exe, newer))
        own_folder = any(s.startswith('VICTORY_SHADER_REPLACE_DIR=') and s.split('=', 1)[1] for s in settings)
        if has[NO_PACK_MARK] and not own_folder and not allow_empty_replace:
            bad.append('the executable holds no replacement programs (built without VICTORY_REPLACE_PACK_DIR): build with it '
                       '(docs/lab.md), or --allow-empty-replace if that is meant')
        if has['this build has no DLSS']:
            bad.append('the executable was built without the DLSS SDK (VICTORY_DLSS_SDK): the title dies some 50 s in')
        if want_ab and not has['A/B phase']:
            bad.append('the executable has no in-run A/B: build with --features ab')
        if want_ab and has['A/B phase'] and not has['A/B frames']:
            bad.append('the executable\'s A/B does not write its frames (built before VICTORY_AB_FRAMES): rebuild from this branch')
        diag = has['frame recorder: the frame is captured']
        if want_ab and diag:
            bad.append('this is a diagnostics build: its frame is 5 to 10 ms slower and weighs the wrong thing; build --features ab without diagnostics')
        if want_diag and not diag:
            bad.append('this needs a diagnostics build (--features diagnostics)')
        for item in settings:
            if item.split('=')[0] in NEEDS_DIAGNOSTICS and not diag:
                bad.append('%s needs a diagnostics build' % item.split('=')[0])
    live, known = live_switches()
    for s in switches:
        for one in s.split('+'):
            if one not in known:
                bad.append('%s is read nowhere in this checkout (a typo, or a switch of another branch)' % one)
            elif one not in live:
                bad.append('%s is read once at the start and cannot change in a running game: compare two sets of runs (lab.py pair) or use victory replay' % one)
    seen = {}
    for item in settings:
        k, _, v = item.partition('=')
        if not k.startswith('VICTORY_') or not _:
            bad.append('%s is not a VICTORY_NAME=value setting' % item)
        if k in seen and seen[k] != v:
            bad.append('%s is set twice (%s and %s)' % (k, seen[k], v))
        seen[k] = v
        if k in switches or any(k in s.split('+') for s in switches):
            bad.append('%s is the switch under test and is also set: it would not go by its variable' % k)
        if k == 'VICTORY_SHADER_REPLACE_DIR' and not (os.path.isdir(v) and any(n.endswith('.dxil') for n in os.listdir(v))):
            bad.append('the replacement folder %s has no .dxil file' % v)
    return bad


def machine():
    """What stands in the way right now, read from the process list (one call)."""
    notes = []
    try:
        out = subprocess.run(['tasklist', '/fo', 'csv', '/nh'], capture_output=True, text=True, timeout=15).stdout.lower()
    except (OSError, subprocess.SubprocessError):
        return notes
    names = [l.split('","')[0].strip('"') for l in out.splitlines()]
    if 'victory.exe' in names:
        notes.append('a game is running now: this run will wait for it')
    if os.path.isdir(LOCK):
        notes.append('another capture holds the lock: this run will wait its turn')
    if any(n in ('rustc.exe', 'link.exe') for n in names):
        notes.append('a build is running: an in-run A/B stands it (both sides are slowed alike), separate runs do not')
    if 'processgovernor.exe' in names:
        notes.append('Process Lasso is running: it trims the game\'s working set')
    return notes


def cmd_preflight(args):
    began = time.time()
    bad = preflight(args.profile, args.switch, args.set, bool(args.switch), args.diagnostics, args.allow_empty_replace)
    notes = machine()
    result = {'valid': not bad, 'why': bad, 'notes': notes, 'seconds': round(time.time() - began, 2), 'exit': 2,
              'line': 'nothing stands against the run (%s)' % ('; '.join(notes) or 'the PC is quiet')}
    finish(args, 'preflight', result)


def cmd_plan(args):
    pairs = pairs_needed(args.sd, args.resolution)
    seconds = pairs * 2 * args.phase
    result = {'valid': True, 'pairs': pairs, 'phase_seconds': args.phase, 'window_seconds': math.ceil(seconds),
              'line': 'a pair\'s difference spreads %.2f ms: %d pairs of %.1f s phases, a window of %d s, give +-%.2f ms'
                      % (args.sd, pairs, args.phase, math.ceil(seconds), args.resolution)}
    finish(args, 'plan', result)


def base_settings(path, run_name):
    """(settings of both sides, capture.sh inputs, reasons not to run) from the base file; `{run}` is the run's name."""
    text = read_text(path)
    if text is None:
        return [], {}, ['no base file %s: one KEY=value a line, the settings every lab run of this PC has '
                        '(VICTORY_CONSOLE, VICTORY_DATA_DIR=..{run}, SAVE_FROM, SAVE_TO=..{run}..), kept outside Git' % path]
    settings, inputs, bad = [], {}, []
    for line in text.splitlines():
        line = line.strip()
        if not line or line.startswith('#'):
            continue
        k, eq, v = line.partition('=')
        v = v.replace('{run}', run_name)
        if eq and k.startswith('VICTORY_'):
            settings.append('%s=%s' % (k, v))
        elif eq and k in BASE_ENV:
            inputs[k] = v
        else:
            bad.append('%s: the line "%s" is neither a VICTORY_ setting nor one of %s' % (path, line[:40], ', '.join(BASE_ENV)))
    return settings, inputs, bad


def cmd_ab(args):
    """The one command: check, run the game once with the switch changing, confirm, judge."""
    switches = args.switch
    stamp = time.strftime('%H%M%S')
    if not re.fullmatch(r'[a-zA-Z0-9_-]{1,40}', args.name):
        finish(args, 'ab', {'valid': False, 'exit': 2, 'why': ['the name may hold letters, digits, - and _ only']})
    name = '%s-%s' % (args.name, stamp)
    base, inputs, bad = base_settings(args.base, name)
    names = {s.split('=')[0] for s in args.set}
    settings = [s for s in base if s.split('=')[0] not in names] + list(args.set)
    bad += preflight('quick', switches, settings, True, allow_empty_replace=args.allow_empty_replace)
    if bad:
        finish(args, 'ab', {'valid': False, 'why': bad, 'exit': 2})
    pairs = max(args.pairs or pairs_needed(args.sd, args.resolution), 12)
    # (Two pairs more than asked: the first phases after the camera's start are left out.)
    window = math.ceil((pairs + 2) * 2 * args.phase)
    # To the world some 80 s (the census of 19/12: 22 s to the first frames, 35 s of menus and load, and slack).
    game = 110 + args.settle + window
    if game > 600:
        finish(args, 'ab', {'valid': False, 'exit': 2, 'why': [
            '%d pairs need a window of %d s, more than one run may hold (600 s of game): ask for a coarser --resolution, or run it twice and judge both' % (pairs, window)]})
    env = dict(os.environ)
    env.pop('CAPTURE_ROOT', None)
    env.update(inputs)
    env.update(QUICK='1', RELEASE='1', LIVE_LADDER='1', LAB='ab', FRAME_DIAGNOSE='1', PRELOAD='1', MEASURE=str(window),
               CAMERA_SETTLE=str(args.settle), GAME_MAX_S=str(game), CAPTURE_LOG='warn,victory_gpu::flight=info')
    for k in ('KEYS', 'NAVIGATE', 'AT', 'PANEL', 'TIMING', 'PROFILE', 'TIMELINE', 'STRICT_PRELOAD', 'REFERENCE_SHA256', 'FRESH_PATH', 'HITCH_DIAG',
              'DIAGNOSTIC_MOVE', 'ETW_HARDFAULT', 'NO_PACK'):
        env.pop(k, None)
    if args.allow_empty_replace:
        env['NO_PACK'] = '1'  # (capture.sh refuses an executable without the pack otherwise)
    settings = settings + ['VICTORY_AB=%sr,%s' % (args.phase, '+'.join(switches)), 'VICTORY_AB_FRAMES=1']
    bash = os.environ.get('LAB_BASH', r'C:\Program Files\Git\bin\bash.exe')
    script = os.path.join(HERE, '..', 'capture', 'capture.sh').replace('\\', '/')
    command = [bash, script, name] + settings
    if args.dry_run:
        finish(args, 'ab', {'valid': True, 'pairs': pairs, 'window_seconds': window, 'command': command, 'notes': machine(),
                            'environment': {k: env[k] for k in ('QUICK', 'RELEASE', 'LIVE_LADDER', 'LAB', 'FRAME_DIAGNOSE', 'PRELOAD', 'MEASURE', 'CAMERA_SETTLE', 'GAME_MAX_S', 'CAPTURE_LOG') + tuple(inputs)},
                            'line': 'not started (--dry-run): %d pairs of %.1f s phases, a window of %d s, the game closed at %d s at the latest'
                                    % (pairs, args.phase, window, game)})
    began = time.time()
    done = subprocess.run(command, env=env, capture_output=True, text=True)
    root = PROFILE
    made = sorted((d for d in os.listdir(root) if d.startswith(name + '-')), key=lambda d: mtime(os.path.join(root, d)))
    said = (done.stdout or '').strip().splitlines()
    if not made:
        finish(args, 'ab', {'valid': False, 'exit': 2, 'why': ['capture.sh made no run folder: %s' % (said[-1] if said else done.stderr.strip()[-300:])]})
    folder = os.path.join(root, made[-1])
    with open(os.path.join(folder, 'capture.out'), 'w', encoding='utf-8') as f:
        f.write(done.stdout or '')
    run = Run(folder)
    after = (run.log.camera + args.settle) if run.log.camera else None
    result = judge_ab(run.log, switches[0], 2, after, args.resolution, not args.work_may_differ)
    extra = [w for w in checks(run, args.expect, args.forbid, args.allow_empty_replace) if 'frames in the window' not in w]
    for s in switches:
        if run.log.switches and 'ab' not in run.log.switches.get(s, 'ab'):
            extra.append('%s was read once as %s: its phases changed nothing' % (s, run.log.switches[s]))
    if not extra and not args.no_reference:
        drift = against_reference(run, set(switches) | {s.split('=')[0] for s in args.set})
        result['reference'] = 'none blessed: the baseline was not held against a run called good' if drift is None else REFERENCE
        extra += drift or []
    stopped = [l for l in said if 'STOPPED' in l or 'NOT RUN' in l]
    if stopped:
        extra.insert(0, 'capture.sh: ' + stopped[-1])
    result['why'] = extra + result.get('why', [])
    result['valid'] = result.get('valid', False) and not extra
    if run.t0 is None:
        # Refused before the launch: not a void measurement, nothing ran.
        result['why'], result['exit'] = extra[:1], 2
    result.update(run=run.name, seconds=round(time.time() - began), build_sha256=run.sha)
    with open(os.path.join(folder, 'lab.json'), 'w', encoding='utf-8') as f:
        json.dump(result, f, indent=1, sort_keys=True)
    finish(args, 'ab', result)


def commits_since(when, *paths):
    """Commits of this checkout that touched `paths` after `when` (seconds), or None when git cannot say."""
    try:
        out = subprocess.run(['git', '-C', REPO, 'log', '--oneline', '--since=@%d' % when, '--'] + list(paths),
                             capture_output=True, text=True, timeout=20)
    except (OSError, subprocess.SubprocessError):
        return None
    return len(out.stdout.splitlines()) if out.returncode == 0 else None


def cmd_frames(args):
    """The recorded frames `victory replay` can judge a change of the card's work on, and how stale each is."""
    rows = []
    for folder, dirs, files in os.walk(args.root):
        if 'shaders.bin' not in files and 'frame.bin' not in files:
            continue
        dirs[:] = []
        size = sum(os.path.getsize(os.path.join(folder, f)) for f in files)
        when = max(os.path.getmtime(os.path.join(folder, f)) for f in files)
        row = {'frame': folder, 'gib': round(size / 2 ** 30, 2), 'recorded': time.strftime('%Y-%m-%d %H:%M', time.localtime(when))}
        if 'failed.txt' in files or 'frame.bin' not in files:
            row['state'] = 'incomplete (no frame.bin): cannot be replayed'
        else:
            layer = commits_since(when, 'crates/victory-gpu/src', ':!crates/victory-gpu/src/replay')
            shader = commits_since(when, 'crates/victory-shader/src')
            stale = []
            if layer:
                stale.append('%d commits changed what the layer sends since: record again before judging a change that leans on them' % layer)
            if shader:
                stale.append('%d commits changed the translator since: replay with --retranslate' % shader)
            if layer is None:
                stale.append('git could not say what changed since')
            row['state'] = '; '.join(stale) or 'fresh: nothing of the layer or the translator changed since'
            row['fresh'] = not stale
        rows.append(row)
        print('%-48s %6.2f GiB  %s  %s' % (folder[-48:], row['gib'], row['recorded'], row['state']))
    usable = [r for r in rows if 'fresh' in r]
    finish(args, 'frames', {'valid': True, 'frames': rows, 'line': '%d recorded frames under %s, %d complete, %d fresh, %.1f GiB in all'
                            % (len(rows), args.root, len(usable), sum(1 for r in usable if r['fresh']), sum(r['gib'] for r in rows))})


def cmd_census(args):
    names = [d for d in os.listdir(args.root) if d != 'runner' and os.path.isdir(os.path.join(args.root, d))]
    names.sort(key=lambda d: mtime(os.path.join(args.root, d, 'requested-settings.txt')) or mtime(os.path.join(args.root, d)) or 0)
    rows = []
    total = {'runs': 0, 'usable': 0, 'wall': 0.0, 'void_wall': 0.0, 'game': 0.0, 'void_game': 0.0, 'flagged': 0, 'wait': 0.0, 'menu': 0.0, 'world': 0.0, 'settle': 0.0, 'window': 0.0, 'end': 0.0}
    reasons = {}
    for name in names[-args.last:]:
        run = Run(os.path.join(args.root, name))
        log = run.log
        bad = checks(run)
        # A run with a window and a report gave a number; the reasons that remain make it one not to compare.
        hard = [w for w in bad if not w.startswith(('VICTORY_', 'the log has no list', 'only ', 'under 3', 'a replacement set', 'pipelines were'))]
        usable = run.window is not None and run.report and not hard
        soft = [w for w in bad if w not in hard] if usable else []
        row = {'run': name, 'usable': usable, 'why': bad, 'profile': run.mode.get('profile', '?')}
        asked, t0 = run.asked, run.t0
        if t0 and asked:
            first = log.rates[0][0] if (not log.missing and log.rates) else None
            world = None if log.missing else log.world_at()
            end = run.ended or (log.last if not log.missing else None) or t0
            row['wait'] = max(0.0, t0 - asked)
            row['menu'] = (first - t0) if first else None
            row['world'] = (world - first) if (world and first) else None
            row['settle'] = (run.window[0] - world) if (run.window and world) else None
            row['window'] = (run.window[1] - run.window[0]) if run.window else None
            row['end'] = max(0.0, end - run.window[1]) if run.window else None
            row['wall'] = max(end, t0) - asked
            row['game'] = max(end, t0) - t0
        else:
            row['wall'] = row['game'] = 0.0
        rows.append(row)
        total['runs'] += 1
        total['wall'] += row['wall']
        total['game'] += row['game']
        if usable:
            total['usable'] += 1
            total['flagged'] += 1 if soft else 0
            for k in ('wait', 'menu', 'world', 'settle', 'window', 'end'):
                total[k] += row.get(k) or 0.0
            for w in soft:
                key = 'measured, but ' + re.sub(r'[\d,.]+', 'N', w.split(':')[0])[:70]
                reasons[key] = reasons.get(key, 0) + 1
        else:
            total['void_wall'] += row['wall']
            total['void_game'] += row['game']
            key = 'void: ' + re.sub(r'\d+', 'N', (bad or ['no report was written'])[0].split('(')[0].split(':')[0]).strip()[:80]
            got = reasons.setdefault(key, [0, 0.0])
            got[0] += 1
            got[1] += row['game']
    if args.rows:
        for r in rows:
            f = lambda v: '%5.0f' % v if v is not None else '    -'
            print('%-34s %-10s %s wait%s menu%s world%s settle%s window%s end%s  %s' % (
                r['run'][:34], r['profile'], 'ok  ' if r['usable'] else 'VOID', f(r.get('wait')), f(r.get('menu')), f(r.get('world')),
                f(r.get('settle')), f(r.get('window')), f(r.get('end')), '' if r['usable'] else (r['why'] or ['no report'])[0][:90]))
    n, u = total['runs'], max(1, total['usable'])
    print('%d runs: %d gave a number (%d of them with a flag against comparing it), %d void' % (n, total['usable'], total['flagged'], n - total['usable']))
    print('wall %.0f min, of it waiting for a turn and preloading %.0f min; the game ran %.0f min, %.0f min (%.0f %%) of it in void runs' % (
        total['wall'] / 60, (total['wall'] - total['game']) / 60, total['game'] / 60, total['void_game'] / 60,
        100 * total['void_game'] / max(1.0, total['game'])))
    print('a usable run, mean seconds: wait and preload %.0f, launch to first frames %.0f, menus and load to the world %.0f, '
          'settle %.0f, window %.0f, close and report %.0f' % tuple(total[k] / u for k in ('wait', 'menu', 'world', 'settle', 'window', 'end')))
    measured = total['window']
    print('measured seconds are %.1f %% of the game\'s running time' % (100 * measured / max(1.0, total['game'])))
    for key, v in sorted(reasons.items(), key=lambda kv: -(kv[1][0] if isinstance(kv[1], list) else kv[1])):
        if isinstance(v, list):
            print('  %3d runs %5.1f min  %s' % (v[0], v[1] / 60, key))
        else:
            print('  %3d runs            %s' % (v, key))
    total['reasons'] = reasons
    finish(args, 'census', {'valid': True, 'totals': total, 'rows': rows if args.json else None,
                            'line': '%d runs read from %s' % (n, args.root)})


def main():
    p = argparse.ArgumentParser(description=__doc__.split('\n\n')[0], formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = p.add_subparsers(dest='command', required=True)

    def common(s, checks_too=True):
        s.add_argument('--json', action='store_true', help='also print the result as JSON')
        if checks_too:
            s.add_argument('--expect', action='append', default=[], metavar='REGEX', help='a line the log must have (repeatable)')
            s.add_argument('--forbid', action='append', default=[], metavar='REGEX', help='a line the log must not have (repeatable)')
            s.add_argument('--allow-empty-replace', action='store_true', help='a replacement set of 0 files is meant')
            s.add_argument('--work-may-differ', action='store_true', help='the two sides may draw a different number of draws')
            s.add_argument('--resolution', type=float, default=RESOLUTION, help='the difference worth finding, ms (0.3)')
            s.add_argument('--no-reference', action='store_true', help='do not hold the baseline against the blessed run')

    s = sub.add_parser('ab', help='one game, the switch on and off in turn')
    s.add_argument('name')
    s.add_argument('--switch', action='append', required=True, help='the switch under test (several: they go on and off together)')
    s.add_argument('--set', action='append', default=[], metavar='VICTORY_X=V', help='a setting of both sides')
    s.add_argument('--base', default=BASE, help='the file of this PC\'s settings of every run (%s)' % BASE)
    s.add_argument('--phase', type=float, default=PHASE, help='seconds a phase lasts: a whole turn of the camera (%s)' % PHASE)
    s.add_argument('--pairs', type=int, help='pairs of phases (default: from --sd and --resolution, 12 at least)')
    s.add_argument('--sd', type=float, default=PAIR_SD, help='the spread of one pair\'s difference, ms: an earlier run\'s pair_sd_ms (%s)' % PAIR_SD)
    s.add_argument('--settle', type=int, default=8, help='seconds of turning camera before the phases count (8)')
    s.add_argument('--dry-run', action='store_true', help='check and print the command; start nothing')
    common(s)
    s.set_defaults(func=cmd_ab)

    s = sub.add_parser('judge', help='the verdict of an in-run A/B that exists')
    s.add_argument('run')
    s.add_argument('--switch')
    s.add_argument('--skip', type=int, default=2, help='phases left out at the start (2)')
    s.add_argument('--from-start', action='store_true', help='count pairs from before the camera turned too')
    common(s)
    s.set_defaults(func=cmd_judge)

    s = sub.add_parser('pair', help='two sets of separate runs')
    s.add_argument('--a', nargs='+', required=True)
    s.add_argument('--b', nargs='+', required=True)
    s.add_argument('--differ', nargs='+', required=True, metavar='VICTORY_X|build', help='what the sides are meant to differ in')
    common(s)
    s.set_defaults(func=cmd_pair)

    s = sub.add_parser('verify', help='was this run what was asked for')
    s.add_argument('run')
    s.add_argument('--differ', nargs='*', default=[], metavar='VICTORY_X', help='what this run is meant to differ in from the blessed one')
    common(s)
    s.set_defaults(func=cmd_verify)

    s = sub.add_parser('bless', help='this run is the baseline every later one is held against')
    s.add_argument('run')
    common(s, False)
    s.set_defaults(func=cmd_bless)

    s = sub.add_parser('diff', help='everything two runs differ in')
    s.add_argument('a')
    s.add_argument('b')
    common(s, False)
    s.set_defaults(func=cmd_diff)

    s = sub.add_parser('preflight', help='refuse a bad run before it starts')
    s.add_argument('--profile', default='quick', help='the build folder under the target dir (quick)')
    s.add_argument('--switch', action='append', default=[])
    s.add_argument('--set', action='append', default=[])
    s.add_argument('--diagnostics', action='store_true', help='the run needs a diagnostics build (a frame recording)')
    s.add_argument('--allow-empty-replace', action='store_true', help='an executable without the replacement programs is meant')
    common(s, False)
    s.set_defaults(func=cmd_preflight)

    s = sub.add_parser('plan', help='how long a window a resolution needs')
    s.add_argument('--sd', type=float, default=PAIR_SD)
    s.add_argument('--resolution', type=float, default=RESOLUTION)
    s.add_argument('--phase', type=float, default=PHASE)
    common(s, False)
    s.set_defaults(func=cmd_plan)

    s = sub.add_parser('frames', help='the recorded frames of victory replay, and how stale each is')
    s.add_argument('--root', default=os.path.join(os.path.dirname(os.path.dirname(BASE)), 'rec'))
    common(s, False)
    s.set_defaults(func=cmd_frames)

    s = sub.add_parser('census', help='where the minutes of past runs went')
    s.add_argument('--root', default=PROFILE)
    s.add_argument('--last', type=int, default=150)
    s.add_argument('--rows', action='store_true', help='a line per run')
    common(s, False)
    s.set_defaults(func=cmd_census)

    args = p.parse_args()
    args.func(args)


if __name__ == '__main__':
    main()
