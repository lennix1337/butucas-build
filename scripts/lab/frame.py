#!/usr/bin/env python3
"""One command that says what a change is worth on the card, on recorded frames, without the game.

    frame.py <name> --b shaders=<folder>                      other translations of some programs
    frame.py <name> --b exe=<victory.exe> --b VICTORY_X=0     another build, a setting
    frame.py <name> --b arg=--no-barriers                     an option of `victory replay`
    frame.py <name> ... --outputs                             also every texture the frame's shaders write, byte for byte
    frame.py queue                                            who has the card and who waits

`--a` gives the other side what it needs beyond the plain recorded frame (the same forms; `--both` for both sides).
Every recorded frame of the list is run (`lab\\frames.txt`: a folder, the title frames in it, a word for it), or those of
`--frame <word>`. Sides alternate (a b b a ..), each a process of its own, and the first loop of each is left out.

One line at the end: `FRAME <name> FASTER -2.95 ms a title frame [+-0.12], picture same` or VOID with the reason; exit code 0, 1 (void).

The card is taken by one at a time, in the order asked: an OS lock, so that a process that dies leaves nothing behind.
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

LAB = os.environ.get('VICTORY_LAB_DIR', r'D:\VIctory-data\lab')
GAME_LOCK = os.path.join(os.path.dirname(LAB), 'capture.lock')
ANSI = re.compile(r'\x1b\[[0-9;]*m')
SETTING = re.compile(r'^VICTORY_[A-Z0-9_]+$')


class Card:
    """The line for the card: a ticket per asker, the lowest living one has it."""

    def __init__(self, name):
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
                return
            if what != said:
                print('  waiting: ' + what, flush=True)
                said = what
            time.sleep(1)

    def leave(self):
        self.file.close()
        try:
            os.remove(self.path)
        except OSError:
            pass


def game():
    """What stands on the card that is not ours, or None."""
    if os.path.isdir(GAME_LOCK):
        return 'a game run has the capture lock'
    out = subprocess.run(['tasklist', '/fo', 'csv', '/nh'], capture_output=True, text=True).stdout.lower()
    # (Any name a copy was given: a replay started beside the line once made a side ten times slower.)
    other = [l.split('","')[0].strip('"') for l in out.splitlines() if l.startswith('"victory')]
    return '%s runs' % other[0] if other else None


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
        r = subprocess.run([s['exe'], 'replay', frame] + s['args'] + extra, env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                           text=True, encoding='utf-8', errors='replace', timeout=90 if key in WARM else 600)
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
    row['programs'] = {m[2]: float(m[1]) / frames for m in re.finditer(r'^ +([\d.]+) +\d+ +(.+?)(?: \(DXIL .*)?$', text, re.M)}
    m = re.search(r'(\d+) of \d+ pipelines made with shaders of the folder given', text)
    row['replaced'] = int(m[1]) if m else None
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


def compare_outputs(frame, a, b):
    """Textures the two sides write differently beyond what one side does from run to run.

    Three runs of a and two of b, in turn: two runs of one side are often equal by luck where a third is not (the order
    in which a shader's lanes take slots is the card's), and a verdict from one pair blamed a change that was innocent.
    A texture differs when the nearest pair across the sides is further apart than twice the furthest pair of a."""
    made = {'a': [], 'b': []}
    try:
        for which in 'ababa':
            code, into, sums = outputs(frame, a if which == 'a' else b)
            made[which].append((into, sums))
            if code or not sums:
                return None, 'a run for the outputs failed (exit code %d)' % code
        A, B = made['a'], made['b']
        if len({frozenset(s) for _, s in A + B}) != 1:
            return None, 'the runs wrote different sets of textures'
        itself, bad = 0, []
        for f in A[0][1]:
            own = {s[f] for _, s in A}
            itself += len(own) > 1
            if own & {s[f] for _, s in B}:
                continue
            path = [[os.path.join(d, f) for d, _ in side] for side in (A, B)]
            far = max((differs(x, y) for i, x in enumerate(path[0]) for y in path[0][i + 1:]), default=0) if len(own) > 1 else 0
            near = min(differs(x, y) for x in path[0] for y in path[1])
            if near > 2 * far:
                bad.append('%s (%d pieces, %d by itself)' % (f[:40], near, far))
        return bad, '%d textures, %d vary from run to run by themselves' % (len(A[0][1]), itself)
    finally:
        for into, _ in made['a'] + made['b']:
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
             'replaced': got['b'][0]['replaced'], 'programs': dict(sorted(programs.items(), key=lambda x: x[1])[:6] + sorted(programs.items(), key=lambda x: x[1])[6:][-4:])}
        if r['replaced'] == 0:
            why.append('%s: no pipeline took a shader of the folder' % word)
        if r['picture'] == 'DIFFERENT' and not args.picture_may_differ:
            why.append('%s: the picture differs' % word)
        if args.outputs and not why:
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
        parts.append('%s %s %+.2f ms a title frame (%.2f to %.2f, spread %.2f), picture %s%s' % (
            word, call, r['delta_ms'], r['a_ms'], r['b_ms'], r['spread_ms'], r['picture'], ', outputs same (%s)' % r['outputs'] if 'outputs' in r and 'outputs_differ' not in r else ''))
        for k, d in r['programs'].items():
            print('    %+.2f  %s' % (d, k))
    print('FRAME %s %s%s' % (args.name, 'VOID ' + '; '.join(why) + '; ' if why else '', ' | '.join(parts)))
    if args.json:
        print(json.dumps({'valid': not why, 'why': why, 'frames': result}, indent=1))
    sys.exit(1 if why else 0)


if __name__ == '__main__':
    main()
