"""The asking side of a resident replay (`victory replay --serve`, docs/replay.md) and the ledger of what was measured.

`lab\\pass\\pass.py` asks through it (a copy lies beside it); `frame.py` sends a server away with `leave`. The server's
folder is the whole protocol: see the head of `apps/victory/src/serve.rs`.
"""
import collections
import datetime
import glob
import hashlib
import json
import os
import shutil
import subprocess
import time
import tomllib

import runner

LAB = os.environ.get('VICTORY_LAB_DIR', r'D:\VIctory-data\lab')
SERVE = os.path.join(LAB, 'serve')

# Reasons a server leaves that say nothing against the request: it is made again once. One that ends in ` runs` names
# another process on the card (a game, a replay beside the line): the asker waits for that one.
AGAIN = ('a capture starts', 'another', 'idle', 'asked to')
# The middle half of a set's loops within this many ms a title frame: the noise of a comparison (AGENTS.md). Wider, and
# something else was at work. On this PC half of the quiet runs spread 0.2 ms or less, three in four 0.33 or less.
QUIET = 0.3
# Runs on a baseline before its texture verdicts are taken as known: what varies by itself is learnt from the player's
# runs, and on a new baseline an unchanged set read 6 textures as different in the first, 19 in the second and none in
# the six after.
SETTLED = 2
# A copy of a set or an executable nobody has asked for in this long is removed.
SNAPSHOT_AGE = 86400
# Up to this many programs whose pipelines are not known to be finished are compiled in the card's turn, as they always
# were. Whole warming processes on 22/12, other work on the machine: none new 5 to 19 s (their own load and the wait
# for quiet), 16 new 11 to 38 s, 32 new 35 to 54 s, 64 new 97 s. So 32 can cost a turn far more than the 10 s over a
# finished set that was aimed at; it is what leaves a comparison of a dozen or two programs as it was. To be set again on
# a quiet PC.
FEW = 32
# One warming process. A whole new path took 413 s on 22/12; it gives up by itself 900 s after the last pipeline.
WARM_S = 1800


# The arms the server keeps (`KEPT` in replay/play/resident.rs).
KEPT = 8


class Gone(Exception):
    """The server left before it answered; the text is why."""


# --- the server -------------------------------------------------------------------------------------------------------

def held(path):
    """Whether a living process holds the file open. One that nobody holds is removed."""
    try:
        os.remove(path)
    except FileNotFoundError:
        return False
    except OSError:
        return True
    return False


def leave(folder=SERVE, wait=30):
    """Sends the server away. True once it, and its card memory, are gone; False, and said, if it is still there after
    `wait` seconds. It does not raise: it is called in `finally` blocks ahead of the card's ticket, which an exception
    here left held."""
    lock, quit_ = os.path.join(folder, 'lock'), os.path.join(folder, 'quit')
    if not held(lock):
        return True
    open(quit_, 'w').close()
    until = time.time() + wait
    while held(lock):
        if time.time() > until:
            print('the resident replay of %s does not leave: its card memory is still taken' % folder, flush=True)
            return False
        time.sleep(.05)
    try:
        os.remove(quit_)
    except OSError:
        pass
    return True


def _toml(path):
    try:
        with open(path, 'rb') as f:
            return tomllib.load(f)
    except (OSError, tomllib.TOMLDecodeError):
        return None


def why_gone(folder):
    """What a server that is gone left to say: its reason, else the end of its log."""
    try:
        with open(os.path.join(folder, 'left'), encoding='utf-8') as f:
            return f.read()
    except OSError:
        pass
    try:
        with open(os.path.join(folder, 'server.log'), encoding='utf-8', errors='replace') as f:
            return 'it died; the end of server.log:\n' + f.read()[-1500:]
    except OSError:
        return 'it died and left no log'


def _state(folder):
    """What the living server says of itself, or None while it has not."""
    try:
        with open(os.path.join(folder, 'lock'), encoding='ascii') as f:
            pid = int(f.read())
    except (OSError, ValueError):
        return None
    state = _toml(os.path.join(folder, 'state.toml'))
    return state if state and state.get('pid') == pid and state.get('phase') != 'starting' else None


def _start(argv, folder, env):
    os.makedirs(folder, exist_ok=True)
    try:
        os.remove(os.path.join(folder, 'left'))
    except OSError:
        pass
    path = os.path.join(folder, 'server.log')
    mode = 'wb' if not os.path.exists(path) or os.path.getsize(path) > 1 << 20 else 'ab'
    with open(path, mode) as log:
        # Its own, without the console or the job of who asked first: it outlives that one.
        flags = subprocess.DETACHED_PROCESS | subprocess.CREATE_NEW_PROCESS_GROUP
        for extra in (subprocess.CREATE_BREAKAWAY_FROM_JOB, 0):
            try:
                return subprocess.Popen(argv, env=env, cwd=folder, stdin=subprocess.DEVNULL, stdout=log, stderr=log, creationflags=flags | extra)
            except OSError:
                if not extra:
                    raise


def ensure(argv, identity, env, replace, folder=SERVE):
    """Returns when a server with this command line and replay identity has its pipelines (warm), starting one if none
    lives. `replace` (the card is the asker's): one that serves something else is sent away; without it, it is left."""
    lock = os.path.join(folder, 'lock')
    process, until = None, time.time() + 900
    while True:
        if time.time() > until:
            raise SystemExit('the resident replay did not get ready in 15 minutes: %s' % os.path.join(folder, 'server.log'))
        if held(lock):
            state = _state(folder)
            if state:
                if state['args'] == argv[1:] and state['identity'] == identity:
                    return
                if process and state['pid'] == process.pid and state['identity'] != identity:
                    raise SystemExit('%s was replaced while this request waited: ask again' % argv[0])
                if not replace:
                    return
                leave(folder)
                process = None
        elif process is None:
            process = _start(argv, folder, env)
        elif process.poll() is not None:
            raise Gone(why_gone(folder))
        time.sleep(.05)


def _loaded(folder):
    """The sets the living server holds the pipelines of, the newest last; none if it has answered nobody yet."""
    try:
        with open(os.path.join(folder, 'loaded.json'), encoding='utf-8') as f, open(os.path.join(folder, 'lock'), encoding='ascii') as lock:
            pid, sets = json.load(f)
            return sets if pid == int(lock.read()) else []
    except (OSError, ValueError):
        return []


def fresh(sets, folder=SERVE):
    """Sends the server away if it has answered others and does not hold one of these sets (digests): called with the
    card in hand, before `ensure`. A pipeline made after lists have recorded some 2,000 different ones runs slower for the
    process's life: the dearest mesh pass of a set asked for after a big one read 1.74 to 1.95 ms, and 1.39 to 1.50 asked
    first (docs/findings-driver-tiers-2026-12-22.md, last section)."""
    held_ = _loaded(folder)
    if held_ and not set(sets) <= set(held_):
        print('  a set the resident replay has not loaded: started again, so that it does not keep the driver\'s first code', flush=True)
        leave(folder)


def loaded(sets, folder=SERVE):
    """Notes the sets of an answer as held by the living server, which keeps the last KEPT arms."""
    now_ = _loaded(folder) + list(sets)
    try:
        with open(os.path.join(folder, 'lock'), encoding='ascii') as lock:
            pid = int(lock.read())
    except (OSError, ValueError):
        return
    with open(os.path.join(folder, 'loaded.json'), 'w', encoding='utf-8') as f:
        json.dump([pid, now_[-KEPT:]], f)


def quoted(text):
    """A TOML basic string: JSON's escapes are all TOML's."""
    return json.dumps(str(text), ensure_ascii=False)


def request(ticket, loops, skip, stamps, arms):
    """The text of a request; `arms` as (words, args)."""
    lines = ['ticket = ' + quoted(ticket), 'loops = %d' % loops, 'skip = %d' % skip, 'stamps = ' + quoted(stamps)]
    for words, args in arms:
        lines += ['[[arm]]', 'words = ' + quoted(words), 'args = [%s]' % ', '.join(map(quoted, args))]
    return '\n'.join(lines) + '\n'


def ask(text, folder=SERVE):
    """Puts a request and waits for its answer."""
    name = '%d-%d.toml' % (time.time_ns(), os.getpid())
    aside, asked, answer = (os.path.join(folder, p + name) for p in ('new-', 'req-', 'res-'))
    lock = os.path.join(folder, 'lock')
    with open(aside, 'w', encoding='utf-8', newline='\n') as f:
        f.write(text)
    os.replace(aside, asked)
    while True:
        response = _toml(answer)
        if response is None and not held(lock):
            response = _toml(answer)
            if response is None:
                raise Gone(why_gone(folder))
        if response is not None:
            break
        time.sleep(.02)
    try:
        os.remove(answer)
    except OSError:
        pass
    if 'leaving' in response:
        # Its card memory is free only once it is gone: the card is not handed on before that.
        until = time.time() + 30
        while held(lock) and time.time() < until:
            time.sleep(.05)
    if 'error' in response:
        raise Gone(response.get('leaving') or response['error']) if 'leaving' in response else SystemExit(response['error'])
    return response


# --- pipelines compiled outside the card's line -----------------------------------------------------------------------
#
# The driver keeps its finished code on disk by the executable's path, and the replay its own libraries for every path
# (docs/replay.md). So a process of the path that measures compiles a set's pipelines, waits for the driver and ends,
# while the card serves others; the run in the card's turn then loads them.

def warming(lab=LAB):
    """The process that warms now, by number, or None. It is not on the card: the card's line does not wait for it."""
    lock = os.path.join(lab, 'warm.lock')
    if not held(lock):
        return None
    try:
        with open(lock, encoding='ascii') as f:
            return int(f.read())
    except (OSError, ValueError):
        return None


def programs(folders):
    """The programs of these folders, each as its name and a digest of its bytes."""
    return {'%s %s' % (os.path.basename(p).lower(), file_digest(p)) for folder in folders
            for p in glob.glob(os.path.join(glob.escape(folder), '*.dxil'))}


def set_identity(folder):
    """A set as a whole: the names and bytes of its programs."""
    return hashlib.sha256('\n'.join(sorted(programs([folder]))).encode()).hexdigest()[:16]


def _notes(path, where):
    """(the programs, the sets) the notes at `path` know as finished at `where`."""
    there = [e for e in entries(path) if e.get('where') == where]
    return set().union(*(e['programs'] for e in there)), set().union(*(e.get('sets', ()) for e in there))


def unfinished(path, where, folders, player):
    """The programs of the set folders whose pipelines may not be finished at `where` (the path that runs, the driver,
    the capture): those no note at `path` has, and of a set never noted as a whole those the player's set does not hold
    as they are. A pipeline joins programs, so a set that only combines or splits measured ones has no new program and
    new pipelines."""
    known, done = _notes(path, where)
    new = programs(folders) - known
    base = programs([player])
    for folder in folders:
        if set_identity(folder) not in done:
            new |= programs([folder]) - base
    return new


def finished(path, where, folders):
    """Notes the set folders and their programs as finished at `where`."""
    known, done = _notes(path, where)
    asked, sets = programs(folders) - known, {set_identity(f) for f in folders} - done
    if asked or sets:
        append(path, {'where': where, 'programs': sorted(asked), 'sets': sorted(sets)})


def warm(exe, capture, load, folders, run=subprocess.run, lab=LAB, env=None):
    """Makes `exe` compile the pipelines of the folders' shaders, one such process at a time on the machine, at below
    normal priority. `run` puts it at the path that measures. Returns what it said when it is done, None if the
    executable cannot (built before `--warm`), failed or took over `WARM_S`: the run compiles them then, as it always
    did."""
    # (The capture goes last: a `replay` whose first word is an option is no replay on the card to the guards of this
    # build and of those before it, `leave.rs`.)
    argv = [exe, 'replay'] + [a for f in folders for a in ('--warm', f)] + ['--warm-lock', os.path.join(lab, 'warm.lock')] + load + [capture]
    turn = os.path.join(lab, 'warm')
    os.makedirs(turn, exist_ok=True)
    capture_lock = os.path.join(os.path.dirname(lab), 'capture.lock')
    told = None
    # (Askers take turns here, before the process starts: one that waited inside at `warm.lock` would be a second
    # `victory.exe` when it runs from the one path, and the card's line knows only the lock's holder as none of its own.)
    with runner._turn(turn):
        while True:
            # (A capture or a game is waited for here, not in the process: from the one path it is a `victory.exe`, and
            # `capture.sh` waits for every one of those to end.)
            while os.path.isdir(capture_lock):
                time.sleep(5)
            try:
                r = run(argv, env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, encoding='utf-8',
                        errors='replace', creationflags=subprocess.BELOW_NORMAL_PRIORITY_CLASS, timeout=WARM_S)
            except subprocess.TimeoutExpired:
                print('  note: the pipelines were not made outside the card\'s line in %d minutes: the PC is full' % (WARM_S // 60))
                return None
            said = [l for l in r.stdout.splitlines() if l.startswith(('warmed: ', 'the warming leaves: '))]
            if said and said[-1].startswith('warmed: '):
                return said[-1][len('warmed: '):]
            if not said:
                if "unexpected argument '--warm'" not in r.stdout:
                    print('  note: the pipelines were not made outside the card\'s line (%d): %s' % (r.returncode, r.stdout[-600:]))
                return None
            if said[-1] != told:
                told = said[-1]
                print('  ' + told, flush=True)
            time.sleep(5)


def warm_first(exe, capture, load, folders, player, driver, path, notes, run=subprocess.run, lab=LAB, env=None):
    """Before the card's line: warms the set folders if more than `FEW` of their programs may not be finished
    (`unfinished`; `player`: the folder of the player's set), or if nothing is noted for this path, driver and capture:
    then the frame's own pipelines are not finished either. `path`: where the executable runs when it measures (the
    driver keeps its code by it). Returns what notes the sets as finished, for who then ran them and so had them
    compiled."""
    where = [os.path.normcase(path), driver, capture_identity(capture)]
    new = unfinished(notes, where, folders, player)

    def note():
        finished(notes, where, folders)

    if len(new) > FEW or not any(e.get('where') == where for e in entries(notes)):
        print('  %d programs whose pipelines are not known to be finished: compiled before the card\'s line (up to '
              'minutes; given up after %d)' % (len(new), WARM_S // 60), flush=True)
        began = time.time()
        said = warm(exe, capture, load, [f for f in folders if programs([f]) & new], run, lab, env)
        if said:
            note()
            print('  (%.0f s outside the line; %s)' % (time.time() - began, said), flush=True)
    return note


# --- what a set is, and what was measured -----------------------------------------------------------------------------

def _made(into, name, fill):
    """The folder `into/name`, made whole by `fill(folder)` if it is not there, and marked as asked for now."""
    there = os.path.join(into, name)
    if not os.path.isdir(there):
        aside = '%s.%d' % (there, os.getpid())
        os.makedirs(aside, exist_ok=True)
        fill(aside)
        try:
            os.rename(aside, there)
        except OSError:  # (another asker made it meanwhile)
            shutil.rmtree(aside, ignore_errors=True)
    os.utime(there)
    for old in os.listdir(into):
        path = os.path.join(into, old)
        try:
            if time.time() - os.stat(path).st_mtime > SNAPSHOT_AGE:
                shutil.rmtree(path, ignore_errors=True)
        except OSError:
            pass
    return there


def snapshot(folder, into):
    """(digest, folder) of a set as it is now: a digest of the names and bytes of its programs, wherever they lie, and a
    folder of `into` named by it that holds exactly those. What runs is that copy: a set written over while its request
    stands in the card's line would otherwise be measured under the digest of what it was."""
    digest, files = hashlib.sha256(), []
    for path in sorted(glob.glob(os.path.join(glob.escape(folder), '*.dxil'))):
        with open(path, 'rb') as f:
            data = f.read()
        name = os.path.basename(path).lower()
        digest.update(('%s %d\n' % (name, len(data))).encode() + data)
        files.append((name, data))

    def fill(to):
        for name, data in files:
            with open(os.path.join(to, name), 'wb') as f:
                f.write(data)

    digest = digest.hexdigest()[:16]
    return digest, _made(into, digest, fill)


def file_digest(path):
    with open(path, 'rb') as f:
        return hashlib.sha256(f.read()).hexdigest()[:16]


def snapshot_exe(exe, into):
    """A copy of the executable as it is now, to run: a rebuild while the request waits changes nothing. One with its own
    Direct3D runtime in a `D3D12` folder beside it runs where it is (runner.py)."""
    if os.path.isdir(os.path.join(os.path.dirname(os.path.abspath(exe)), 'D3D12')):
        return exe
    name = os.path.basename(exe)
    there = _made(into, 'exe-' + file_digest(exe), lambda to: shutil.copy2(exe, os.path.join(to, name)))
    copy = os.path.join(there, name)
    if not os.path.exists(copy):  # (the same bytes under another name)
        shutil.copy2(exe, copy)
    return copy


def capture_identity(capture):
    """A recorded frame: its folder, and the size and time of what it holds."""
    sizes = [os.stat(os.path.join(capture, f)) for f in ('frame.bin', 'contents.bin')]
    return '%s %s' % (os.path.normcase(os.path.abspath(capture)), ' '.join('%d@%d' % (s.st_size, s.st_mtime_ns) for s in sizes))


def identity(exe, capture, env):
    """(replay identity, driver) of an executable. One from before `--identity` is known by its bytes alone."""
    r = subprocess.run([exe, 'replay', capture, '--identity'], env=env, capture_output=True, text=True, timeout=60)
    if r.returncode == 0:
        try:
            said = tomllib.loads(r.stdout)
            return said['replay'], said['driver']
        except (tomllib.TOMLDecodeError, KeyError):
            pass
    digest = file_digest(exe)
    smi = subprocess.run(['nvidia-smi', '--query-gpu=driver_version', '--format=csv,noheader'], capture_output=True, text=True)
    return 'exe-' + digest, smi.stdout.strip()


def key(context, set_programs, words, args):
    """What makes two measurements the same one. The order of the words and their repeats make no difference."""
    said = [context, set_programs, sorted({w for w in words.split('+') if w}), list(args)]
    return hashlib.sha256(json.dumps(said, sort_keys=True).encode()).hexdigest()[:24]


def disturbed(sets):
    """The labels of the sets whose loops spread too wide to be kept: each with `q1`, `q3` (ms a title frame)."""
    return [s['label'] for s in sets if s['q3'] - s['q1'] > QUIET]


def keepable(sets):
    """The sets of a run that go to the ledger, the reference (the first) with them: not one whose loops spread too wide,
    nor one none of whose programs any pipeline took. Without the reference no delta means anything: none."""
    wide = set(disturbed(sets))
    good = [s for s in sets if s['label'] not in wide and s.get('swapped') != 0]
    return good if good and good[0] is sets[0] else []


def now():
    return datetime.datetime.now().strftime('%Y-%m-%d %H:%M:%S')


def append(path, entry):
    """One line, in one write: entries are only ever added (by one at a time, who holds the card)."""
    line = (json.dumps(entry, ensure_ascii=False, separators=(',', ':')) + '\n').encode()
    f = os.open(path, os.O_WRONLY | os.O_APPEND | os.O_CREAT | os.O_BINARY)
    try:
        # A line torn by a process that died is closed, so that it takes no other with it.
        if os.fstat(f).st_size:
            with open(path, 'rb') as r:
                r.seek(-1, os.SEEK_END)
                if r.read(1) != b'\n':
                    line = b'\n' + line
        os.write(f, line)
    finally:
        os.close(f)


def entries(path):
    """The ledger, oldest first; a line that is not whole is passed over."""
    out = []
    try:
        with open(path, encoding='utf-8', errors='replace') as f:
            for line in f:
                try:
                    out.append(json.loads(line))
                except ValueError:
                    pass
    except OSError:
        pass
    return out


def early(s):
    """A set of a run whose lists may have been recorded before the driver had finished its code of their pipelines
    (docs/replay.md "Lists recorded too soon after a load"): it stays in the ledger and answers nobody. So is every set
    without the word of the replay that it waited: all entries from before 23/12, and those of an older executable."""
    return not s.get('settled')


def lookup(ledger, keys, loops):
    """The runs that answer a request of these sets (`keys`, the reference first), oldest first, each as (entry, a set of
    it for every key): those with `loops` loops or more that measured all of them against that reference. A delta is of
    one run: sets measured apart are never put side by side."""
    found = []
    for entry in ledger:
        if entry.get('loops', 0) < loops or entry.get('ref') != keys[0]:
            continue
        have = collections.defaultdict(list)
        for s in entry['sets']:
            if not early(s):
                have[s['key']].append(s)
        rows = [have[k].pop(0) for k in keys if have[k]]
        if len(rows) == len(keys):
            found.append((entry, rows))
    return found


def history(ledger, ref, key, loops):
    """Every run of a set against the reference `ref`, whatever else was beside it, oldest first. `key` None: the
    reference's own row of each run against it."""
    out = []
    for entry in ledger:
        if entry.get('loops', 0) >= loops and entry.get('ref') == ref and not early(entry['sets'][0]):
            rows = entry['sets'][:1] if key is None else [s for s in entry['sets'][1:] if s['key'] == key]
            out += [s for s in rows if not early(s)]
    return out


def verdict(verdicts):
    """What runs said of a set's textures, in a cell: `same`, `3 differ`, or `differ 1/4` when they disagree; `?` when
    all of them were early runs on their baseline (`SETTLED`), which cannot know yet what varies by itself."""
    sure = [t for t in verdicts if not t.get('unconfirmed')]
    use = sure or verdicts
    if not use:
        return '-'
    n = sum(1 for t in use if t['differ'])
    text = 'same' if not n else '%d differ' % len(use[-1]['differ']) if n == len(use) else 'differ %d/%d' % (n, len(use))
    return text if sure else text + '?'


def search(ledger, text):
    """The entries whose name, sets, words, arguments or digests have the text."""
    text = text.lower()
    fields = ('label', 'folder', 'words', 'digest', 'key')
    return [e for e in ledger
            if text in ' '.join([e.get('name', ''), e.get('when', ''), e.get('replay', '')]
                                + [' '.join([str(s.get(f, '')) for f in fields] + s.get('args', [])) for s in e['sets']]).lower()]


def learn(path, baseline, textures):
    """(the textures seen to differ between runs of the same programs, the runs seen before this one), after adding what
    the player's baseline wrote this time (`textures`: name to the hashes of its last loops; None: nothing to add).

    Some textures vary only now and then: two loops of one request often agree by luck, and were told as a difference
    between two sets of identical programs. The baseline runs the same programs in every request, so what it wrote
    before shows them. Kept in `path`, one record a `baseline`: the key of the player's set, which holds the capture, the
    replay, the driver and the programs, so that a changed player starts over and is not itself taken for noise."""
    try:
        with open(path, encoding='utf-8') as f:
            all_ = json.load(f)
    except (OSError, ValueError):
        all_ = {}
    known = all_.setdefault(baseline, {'varies': [], 'first': {}, 'runs': 0})
    varies, first, before = set(known['varies']), known['first'], known.get('runs', 0)
    if textures is None:
        return varies, before
    for name, hashes in textures.items():
        if len(set(hashes)) > 1 or first.setdefault(name, hashes[0]) != hashes[0]:
            varies.add(name)
    known['varies'], known['runs'] = sorted(varies), before + 1
    aside = path + '.tmp'
    with open(aside, 'w', encoding='utf-8') as f:
        json.dump(all_, f, ensure_ascii=False)
    os.replace(aside, path)
    return varies, before


def compare(textures, reference, varies=()):
    """A set's textures against the reference's, each a name with the hashes of its last loops: how many are the same,
    which differ, and how many say nothing because they differ by themselves (`varies`, or between the reference's
    loops). One that only the set writes differently from loop to loop differs, and is named in `unstable` too: a race
    the change under test brought looks exactly so."""
    same, differ, unstable, vary = 0, [], [], 0
    for name in sorted(set(textures) | set(reference)):
        a, b = set(textures.get(name, ())), set(reference.get(name, ()))
        if name in varies or len(b) > 1:
            vary += 1
        elif len(a) > 1:
            differ.append(name)
            unstable.append(name)
        elif a != b:
            differ.append(name)
        else:
            same += 1
    return {'same': same, 'differ': differ, 'unstable': unstable, 'vary': vary}
