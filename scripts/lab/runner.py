"""Every build of `victory` run from one path, so that the driver knows it.

The driver keeps its cache of compiled programs, and Direct3D the store behind it, by the executable's path: a build in
another worktree starts with neither and takes 10 to 15 s to load the replay's kept pipelines, and minutes without
them. From one path the same pipelines load in under a second, whatever the bytes of the file are (measured 22/12/2026;
docs/replay.md, "Pipelines kept on disk").

`run(args, lab)` is `subprocess.run` with `args[0]` copied to `<lab>/psocache/runner/victory.exe` first. Callers of
different builds take turns at the file: one that still runs is renamed aside, and goes at a later call. The process is
started before the turn is given up, so it runs the build it was asked for. A build with its own Direct3D runtime in a
`D3D12` folder beside it runs where it is.
"""
import contextlib
import msvcrt
import os
import shutil
import subprocess
import time

# The guards look for a process named victory*: the card's line (frame.py `game`) and `scripts/capture/capture.sh` before it
# starts the game. Under any other name a replay holds the card and some 3 GB of its memory unseen. The folder is not one
# capture.sh stops processes in (`profile\`).
NAME = 'victory.exe'


@contextlib.contextmanager
def _turn(folder):
    """One at a time in `folder`, by a lock a process that dies lets go."""
    with open(os.path.join(folder, 'turn'), 'a+') as f:
        while True:
            f.seek(0)
            try:
                msvcrt.locking(f.fileno(), msvcrt.LK_NBLCK, 1)
                break
            except OSError:
                time.sleep(0.05)
        try:
            yield
        finally:
            f.seek(0)
            msvcrt.locking(f.fileno(), msvcrt.LK_UNLCK, 1)


def _place(exe, folder):
    """`exe` as `folder/NAME`; the caller has the turn."""
    there = os.path.join(folder, NAME)
    want = os.stat(exe)
    for old in os.listdir(folder):
        if old.endswith('.old'):
            with contextlib.suppress(OSError):  # (still running)
                os.remove(os.path.join(folder, old))
    with contextlib.suppress(OSError):
        have = os.stat(there)
        # (copy2 keeps the time, so the same build is known again without reading it.)
        if (have.st_size, have.st_mtime_ns) == (want.st_size, want.st_mtime_ns):
            return there
    new = there + '.new'
    shutil.copy2(exe, new)
    if os.path.exists(there):
        # (A running executable cannot be written over or removed, but it can be renamed.)
        os.replace(there, '%s.%d.old' % (there, time.time_ns()))
    os.replace(new, there)
    return there


def run(args, lab, timeout=None, **kw):
    """`subprocess.run(args)` with the executable at the one path."""
    exe = os.path.abspath(args[0])
    if os.path.isdir(os.path.join(os.path.dirname(exe), 'D3D12')):
        return subprocess.run(args, timeout=timeout, **kw)
    folder = os.path.join(lab, 'psocache', 'runner')
    os.makedirs(folder, exist_ok=True)
    with _turn(folder):
        process = subprocess.Popen([_place(exe, folder), *args[1:]], **kw)
    with process:
        try:
            out, err = process.communicate(timeout=timeout)
        except BaseException:
            process.kill()
            raise
    return subprocess.CompletedProcess(args, process.returncode, out, err)
