#!/usr/bin/env python3
"""One command that says what a change is worth on the card, on recorded frames, without the game.

    frame.py <name> --b shaders=<folder>                      other translations of some programs
    frame.py <name> --b exe=<victory.exe> --b VICTORY_X=0     another build, a setting
    frame.py <name> --b arg=--no-barriers                     an option of `victory replay`
    frame.py <name> ... --outputs                             also every texture the frame's shaders write, byte for byte
                                                              (the old side also runs at other timings: compare_outputs)
    frame.py queue                                            who has the card and who waits

`--a` gives the other side what it needs beyond the plain recorded frame (the same forms; `--both` for both sides).
Every recorded frame of the list is run (`lab\\frames.txt`: a folder, the title frames in it, a word for it), or those of
`--frame <word>`, or the one capture folder given as `--frame <folder>` (it need not be in the list). Sides alternate
(a b b a ..), each a process of its own, and the first loop of each is left out.

One line at the end: `FRAME <name> FASTER -2.95 ms a title frame [+-0.12], picture same` or VOID with the reason; exit code 0, 1 (void).

The card is taken by one at a time, in the order asked: an OS lock, so that a process that dies leaves nothing behind.
A resident replay (`resident.py`, `lab\\pass\\pass.py`) is sent away first: it holds the frame on the card.
A game that runs or stands in line goes first, since it cannot share the card and its result is lost if it does.
"""
import argparse
import hashlib
import json
import msvcrt
import os
import re
import shutil
import statistics
import subprocess
import sys
import tempfile
import time

# (`-I` leaves the script's folder out of the path.)
sys.path.append(os.path.dirname(os.path.abspath(__file__)))
import resident  # noqa: E402
import runner  # noqa: E402

LAB = os.environ.get('VICTORY_LAB_DIR', r'D:\VIctory-data\lab')
GAME_LOCK = os.path.join(os.path.dirname(LAB), 'capture.lock')
ANSI = re.compile(r'\x1b\[[0-9;]*m')
SETTING = re.compile(r'^VICTORY_[A-Z0-9_]+$')


class Card:
    """The line for the card: a ticket per asker, the lowest living one has it."""

    def __init__(self, name):
        self.name = name
        self.dir = os.path.join(LAB, 'card')
        os.makedirs(self.dir, exist_ok=True)
        self.path = os.path.join(self.dir, '%020d-%d.ticket' % (time.time_ns(), os.getpid()))
        self.file = open(self.path, 'w')
        self.file.write(' ' + name)
        self.file.flush()
        self.file.seek(0)
        msvcrt.locking(self.file.fileno(), msvcrt.LK_NBLCK, 1)

    @staticmethod
    def living(folder):
        """Tickets whose process still holds them; those of the dead are removed."""
        out = []
        for f in sorted(os.listdir(folder)):
            path = os.path.join(folder, f)
            if not f.endswith('.ticket'):
                continue
            try:
                os.remove(path)  # (an open file cannot be removed: one that can has no process)
            except FileNotFoundError:
                pass
            except OSError:
                out.append(path)
        return out

    def wait(self):
        said = None
        while True:
            line = self.living(self.dir)
            ahead = line.index(self.path) if self.path in line else 0
            # (Looked at only by the first in line: a process list costs 0.2 s.)
            what = '%d ahead' % ahead if ahead else game()
            if not what:
                break
            if what != said:
                print('  waiting: ' + what, flush=True)
                said = what
            time.sleep(1)
        # (A resident replay holds the frame on the card, and two do not fit. It leaves by itself when another's turn
        # comes; asked here, it is gone before the other loads. Who asks it names the ticket `serve ..`.)
        # (The card is not free until it is gone, and nobody else has the turn: it is asked again. `is False`: `lab\pass`
        # has a copy of `resident.py` of its own, which an older one says nothing by.)
        while not self.name.startswith('serve ') and resident.leave(os.path.join(LAB, 'serve')) is False:
            pass

    def leave(self):
        self.file.close()
        try:
            os.remove(self.path)
        except OSError:
            pass


# A cargo test executable of the crates that use no card (`<crate>-<16 hex digits>.exe`).
PLAIN_TEST = re.compile(r'victory_(?:shader|xlate|core|formats|loader|hle)-[0-9a-f]{16}\.exe$')


def game():
    """What stands on the card that is not ours, or None."""
    if os.path.isdir(GAME_LOCK):
        return 'a game run has the capture lock'
    out = subprocess.run(['tasklist', '/fo', 'csv', '/nh'], capture_output=True, text=True).stdout.lower()
    # (Any name a copy was given: a replay started beside the line once made a side ten times slower. A process that
    # only warms pipelines is not on the card.)
    # (The copy of `resident.py` beside `pass.py` may be from before it.)
    warm = str(resident.warming(LAB)) if hasattr(resident, 'warming') else None
    # (Nor is a unit test of a crate that opens no device: one of them once held the whole line for minutes.)
    other = [w[0].strip('"') for w in (l.split('","') for l in out.splitlines()) if w[0].startswith('"victory') and w[1] != warm
             and not PLAIN_TEST.match(w[0].strip('"'))]
    return '%s runs' % other[0] if other else foreign()


def foreign():
    """A program of somebody else that computes on the card (no window, no pictures), or None. 24/12: a speech recogniser of
    another session took a third of the card's memory and most of its time; a game run beside it had frames of half a second."""
    try:
        out = subprocess.run(['nvidia-smi', 'pmon', '-c', '1', '-s', 'u'], capture_output=True, text=True, timeout=20).stdout
    except (OSError, subprocess.TimeoutExpired):
        return None
    rows = [l.split() for l in out.splitlines() if l.strip() and not l.startswith('#')]
    busy = [w for w in rows if len(w) > 4 and w[2] == 'C' and w[1].isdigit()]
    return 'a program of another (%s, process %s) computes on the card' % (w[-1], w[1]) if (w := busy[0] if busy else None) else None


def side(words, both):
    """The forms of --a and --b, sorted out."""
    s = {'exe': os.path.join(LAB, 'victory-lab.exe'), 'env': {}, 'args': []}
    for w in both + words:
        key, eq, value = w.partition('=')
        if not eq:
            sys.exit('%s: not exe=, shaders=, arg= or VICTORY_X=' % w)
        if key == 'exe':
            s['exe'] = value
        elif key == 'shaders':
            if not any(f.endswith('.dxil') for f in os.listdir(value)):
                sys.exit('%s holds no .dxil' % value)
            s['args'] += ['--shaders', value]
        elif key == 'arg':
            s['args'] += value.split(' ')
        elif SETTING.match(key):
            s['env'][key] = value
        else:
            sys.exit('%s: not exe=, shaders=, arg= or VICTORY_X=' % w)
    if not os.path.isfile(s['exe']):
        sys.exit('no executable %s' % s['exe'])
    return s


WARM = set()


def replay(frame, s, extra):
    # (The shell's own VICTORY_ settings are not a side's: an A/B that differs in one nobody named says nothing.)
    env = {k: v for k, v in os.environ.items() if not k.startswith('VICTORY_')}
    env.update(s['env'])
    try:
        # (A run takes 10 to 25 s, and one that stands longer hangs; but a side's first one may have the driver compile every
        # program of a shaders folder, which takes minutes.)
        key = repr(s)
        r = runner.run([s['exe'], 'replay', frame] + s['args'] + extra, LAB, env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                       text=True, encoding='utf-8', errors='replace', timeout=90 if key in WARM else 900)
        WARM.add(key)
    except subprocess.TimeoutExpired:
        return -1, 'hangs: stopped'
    return r.returncode, ANSI.sub('', r.stdout)


def parse(text, frames):
    m = re.search(r'^  loops, ms: ([\d. ]+)$', text, re.M)
    if not m:
        return None
    loops = [float(x) for x in m[1].split()]
    row = {'ms': [x / frames for x in (loops[1:] or loops)]}
    m = re.search(r'picture .*?blake3 ([0-9a-f]+);', text)
    row['picture'] = m[1] if m else None
    # (A picture that the unchanged frame does not give back says nothing about a change: the upscaler's work is not in a
    # capture, so what is presented can be its output of before the frame, whatever the frame's programs write.)
    m = re.search(r'picture: differs from the presented one, PSNR ([\d.]+) dB', text)
    row['unchecked'] = "upscaler's work is not in the capture" in text or bool(m) and float(m[1]) < 30
    row['programs'] = {m[2]: float(m[1]) / frames for m in re.finditer(r'^ +([\d.]+) +\d+ +(.+?)(?: \(DXIL .*)?$', text, re.M)}
    m = re.search(r'(\d+) of \d+ pipelines made with shaders of the folder given', text)
    row['replaced'] = int(m[1]) if m else None
    # (The replay's own note: the system moves memory to the PC's in the middle of a frame. 26/12: one side against itself
    # took 98 ms and 958, and a change of nothing read as 2.7 ms three times in a row.)
    row['over'] = 'over the budget' in text
    return row


def outputs(frame, s):
    """A digest and the bytes' file of every texture the frame's shaders write."""
    into = tempfile.mkdtemp(prefix='frame-', dir=LAB)
    code, text = replay(frame, s, ['--awake', '--images', into, '--raw'])
    return code, into, {f: hashlib.blake2b(open(os.path.join(into, f), 'rb').read()).hexdigest() for f in os.listdir(into) if f.endswith('.bin')}


def differs(a, b):
    """How many of a texture's 4 KiB pieces differ."""
    x, y = open(a, 'rb').read(), open(b, 'rb').read()
    return abs(len(x) - len(y)) + sum(x[i:i + 4096] != y[i:i + 4096] for i in range(0, len(x), 4096))


# Options of `victory replay` that move the work in time and leave what is asked of the card as it was. Each only adds
# waits, so a value the old side takes under one of them is a value the unchanged programs may write.
CONTROLS = ('--wait-all', '--wait-lists')


def judge(old, new, far_of, near_of):
    """Whether a texture's digests under the change are beyond what the old side does.

    `old` and `new` are lists of (digest, file) of one texture; `old` holds the old side's runs, the controls' included.
    A digest the old side also took is no difference. Where the old side always wrote the same, any other digest is one.
    Where it did not (the texture depends on the card's timing) the nearest pair across the sides has to be further
    apart than twice the furthest pair of the old side. Returns None or (near, far)."""
    seen = {d for d, _ in old}
    if seen & {d for d, _ in new}:
        return None
    far = 0
    if len(seen) > 1:
        far = max(far_of(x, y) for i, (_, x) in enumerate(old) for _, y in old[i + 1:])
    near = min(near_of(x, y) for _, x in old for _, y in new)
    return (near, far) if near > 2 * far else None


def compare_outputs(frame, a, b):
    """Textures the two sides write differently beyond what the old side does by itself.

    Three runs of a and two of b, in turn, and then the control: a once with each of `CONTROLS`. Some 80 of the 526
    textures of the street frame depend on the order in which the card's work is done (which lane takes a slot, which
    dispatch ends first); each has two values or so, and runs of one side are often equal by luck, so that runs of a
    alone blamed innocent changes (28 textures for one barrier change, all of which the old side wrote too in a second
    sitting). The control moves a's work in time without changing it. What it cannot see is a value the old side takes
    only rarely: a texture reported as different is worth one more run of the command."""
    made = {'a': [], 'b': [], 'control': []}
    todo = [('a', a), ('b', b), ('a', a), ('b', b), ('a', a)]
    todo += [('control', dict(a, args=a['args'] + [c])) for c in CONTROLS if c not in a['args']]
    try:
        for which, s in todo:
            code, into, sums = outputs(frame, s)
            made[which].append((into, sums))
            if code or not sums:
                return None, 'a run for the outputs failed (exit code %d)' % code
        every = made['a'] + made['b'] + made['control']
        if len({frozenset(s) for _, s in every}) != 1:
            return None, 'the runs wrote different sets of textures'
        old = made['a'] + made['control']
        itself, control_only, bad = 0, 0, []
        for f in made['a'][0][1]:
            plain = {s[f] for _, s in made['a']}
            own = {s[f] for _, s in old}
            itself += len(own) > 1
            control_only += len(own) > 1 and len(plain) == 1
            x, y = ([(s[f], os.path.join(d, f)) for d, s in runs] for runs in (old, made['b']))
            far = judge(x, y, differs, differs)
            if far:
                bad.append('%s (%d pieces, %d by itself)' % (f[:40], far[0], far[1]))
        return bad, '%d textures, %d vary by themselves (%d of them seen only in the control)' % (
            len(made['a'][0][1]), itself, control_only)
    finally:
        for into, _ in made['a'] + made['b'] + made['control']:
            shutil.rmtree(into, ignore_errors=True)


def main():
    p = argparse.ArgumentParser(description=__doc__.split('\n\n')[0])
    p.add_argument('name')
    p.add_argument('--a', action='append', default=[])
    p.add_argument('--b', action='append', default=[])
    p.add_argument('--both', action='append', default=[])
    p.add_argument('--frame', help='only the recorded frames of this word')
    p.add_argument('--runs', type=int, default=3, help='processes a side (3)')
    p.add_argument('--loops', type=int, default=4, help='loops a process, the first left out (4)')
    p.add_argument('--outputs', action='store_true')
    p.add_argument('--picture-may-differ', action='store_true')
    p.add_argument('--json', action='store_true')
    args = p.parse_args()
    if args.name == 'queue':
        folder = os.path.join(LAB, 'card')
        line = Card.living(folder) if os.path.isdir(folder) else []
        for path in line:
            with open(path) as f:
                f.seek(1)
                print(os.path.basename(path)[21:], f.read())
        print('%d in line; %s' % (len(line), game() or 'no game'))
        return
    a, b = side(args.a, args.both), side(args.b, args.both)
    if a == b:
        sys.exit('the sides are the same: give --b')
    frames = []
    if args.frame and os.path.isfile(os.path.join(args.frame, 'frame.bin')):
        # (The recorder writes one picture a present.)
        presents = sum(bool(re.fullmatch(r'frame-\d+\.png', f)) for f in os.listdir(args.frame))
        word = os.path.basename(os.path.dirname(os.path.abspath(args.frame)))
        frames.append((args.frame, max(presents, 1), word))
    else:
        with open(os.path.join(LAB, 'frames.txt'), encoding='utf-8') as f:
            for l in f:
                w = l.split()
                if len(w) >= 3 and not l.startswith('#') and args.frame in (None, w[2]):
                    frames.append((w[0], int(w[1]), w[2]))
    if not frames:
        sys.exit('no recorded frame of that word in frames.txt')
    result, why = {}, []
    for folder, n, word in frames:
        got = {'a': [], 'b': []}
        todo, again = list(('abba' * args.runs)[:2 * args.runs]), 0
        while todo:
            which = todo.pop(0)
            # (One turn a process, so that another's question waits seconds, not minutes.)
            card = Card('%s %s' % (args.name, word))
            try:
                card.wait()
                code, text = replay(folder, a if which == 'a' else b, ['--awake', '--loops', str(args.loops), '--timing', 'detailed'])
            finally:
                card.leave()
            row = parse(text, n) if code == 0 else None
            if not row:
                tail = [l for l in text.splitlines() if l.strip()][-1:]
                if "unrecognized subcommand 'replay'" in text:
                    tail = ['built without --features diagnostics']
                why.append('%s: side %s failed (exit code %d): %s' % (word, which, code, ' '.join(tail)[:200]))
                break
            got[which].append(row)
            # A run a tenth slower than the best of its side had company on the card (one that stands outside the line):
            # it is taken out and made again, three times at most, and said.
            best = min(statistics.median(r['ms']) for r in got[which])
            slow = [r for r in got[which] if statistics.median(r['ms']) > 1.1 * best]
            if slow and again < 3:
                got[which] = [r for r in got[which] if r not in slow]
                todo += [which] * len(slow)
                again += len(slow)
                print('  %s %s: %d run(s) again, something else was on the card' % (word, which, len(slow)), flush=True)
            print('  %s %s %.2f ms a title frame' % (word, which, statistics.median(row['ms'])), flush=True)
        if why:
            break
        # The two quickest runs of a side: what disturbs a run (a cold first one, company on the card) only adds to it.
        A, B = (sorted(statistics.median(r['ms']) for r in got[k])[:2] for k in 'ab')
        delta = statistics.mean(B) - statistics.mean(A)
        spread = max(max(A) - min(A), max(B) - min(B))
        pics = {k: {r['picture'] for r in got[k]} for k in 'ab'}
        programs = {}
        for k in {k for r in got['a'] + got['b'] for k in r['programs']}:
            # (A program missing on one side is under what the list prints: unknown, not 0.)
            x, y = ([r['programs'].get(k) for r in got[s]] for s in 'ab')
            if None not in x and None not in y:
                d = statistics.median(y) - statistics.median(x)
                if abs(d) > .03:
                    programs[k] = round(d, 2)
        r = {'a_ms': round(statistics.mean(A), 2), 'b_ms': round(statistics.mean(B), 2), 'delta_ms': round(delta, 2), 'spread_ms': round(spread, 2),
             'picture': 'same' if pics['a'] == pics['b'] and len(pics['a']) == 1 else 'varies by itself' if len(pics['a']) > 1 else 'DIFFERENT',
             'picture_checks_nothing': any(r['unchecked'] for r in got['a']),
             'replaced': got['b'][0]['replaced'], 'programs': dict(sorted(programs.items(), key=lambda x: x[1])[:6] + sorted(programs.items(), key=lambda x: x[1])[6:][-4:])}
        if r['replaced'] == 0:
            why.append('%s: no pipeline took a shader of the folder' % word)
        if any(x['over'] for x in got['a'] + got['b']):
            why.append("%s: the card's memory was over its budget, so the times are not the card's (what else holds it?)" % word)
        if r['picture'] == 'DIFFERENT' and not args.picture_may_differ:
            why.append('%s: the picture differs' % word)
        if args.outputs and not [w for w in why if 'over its budget' not in w]:
            card = Card('%s %s outputs' % (args.name, word))
            try:
                card.wait()
                bad, note = compare_outputs(folder, a, b)
            finally:
                card.leave()
            r['outputs'] = note
            if bad is None:
                why.append('%s: %s' % (word, note))
            elif bad:
                r['outputs_differ'] = bad
                why.append('%s: %d textures differ: %s' % (word, len(bad), '; '.join(bad[:3])))
        result[word] = r
    parts = []
    for word, r in result.items():
        # (Less than the spread of one side's own runs is not told from nothing.)
        call = 'FLAT' if abs(r['delta_ms']) <= r['spread_ms'] else 'FASTER' if r['delta_ms'] < 0 else 'SLOWER'
        picture = r['picture'] + (' (checks nothing on this capture: use --outputs)' if r['picture_checks_nothing'] else '')
        parts.append('%s %s %+.2f ms a title frame (%.2f to %.2f, spread %.2f), picture %s%s' % (
            word, call, r['delta_ms'], r['a_ms'], r['b_ms'], r['spread_ms'], picture, ', outputs same (%s)' % r['outputs'] if 'outputs' in r and 'outputs_differ' not in r else ''))
        for k, d in r['programs'].items():
            print('    %+.2f  %s' % (d, k))
    print('FRAME %s %s%s' % (args.name, 'VOID ' + '; '.join(why) + '; ' if why else '', ' | '.join(parts)))
    if args.json:
        print(json.dumps({'valid': not why, 'why': why, 'frames': result}, indent=1))
    sys.exit(1 if why else 0)


if __name__ == '__main__':
    main()
