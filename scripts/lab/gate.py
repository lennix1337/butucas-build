#!/usr/bin/env python3
"""Whether the game may be opened for a measurement. `capture.sh` asks before every run; exit 0 is yes.

19/12 had 360 runs: 141 ended without a measured window, and 212 of the 219 others had Reflex on, which the player
does not. Attention did not prevent it, so this does. A run needs, all of them:

  WHY='<what is expected, with a number>'   a question that a recorded frame, a log or the code cannot answer
  a place in the day's budget               3 runs (`limit=<n>` in the ledger's file beside it, the owner's to change)
  nobody at the PC                          no key or mouse for 5 minutes: a run loses its window to whoever types
                                            (WAIT_IDLE=<minutes> waits that long for it)
                                            The owner's word stands in for it until the time in `pc-free-until.txt` beside
                                            the ledger (`YYYY-MM-DD HH:MM`, written when he says so): some programs make input
                                            of their own once a minute and the five minutes never come
  the player's settings                     Reflex off, no frame generation, or WHY says the setting's name

The ledger (`D:\\VIctory-data\\lab\\runs.csv`, not in Git) keeps the time, the name and the reason of each run let through.
"""
import ctypes
import datetime
import os
import sys
import time

LAB = os.environ.get('VICTORY_LAB', r'D:\VIctory-data\lab')
LEDGER, LIMIT = os.path.join(LAB, 'runs.csv'), os.path.join(LAB, 'runs-limit.txt')
IDLE_S = 300
FREE = os.path.join(LAB, 'pc-free-until.txt')
NOT_THE_PLAYERS = {'VICTORY_REFLEX': ('on', '1', 'boost'), 'VICTORY_FRAMEGEN': ('1',), 'VICTORY_FRAME_GEN': ('1',)}


def sees_the_desktop():
    """A service's session (0) has no keyboard: it would say nobody was here for days."""
    session = ctypes.c_uint(0)
    return bool(ctypes.windll.kernel32.ProcessIdToSessionId(os.getpid(), ctypes.byref(session))) and session.value != 0


def idle_seconds():
    class Last(ctypes.Structure):
        _fields_ = [('size', ctypes.c_uint), ('tick', ctypes.c_uint)]
    last = Last(ctypes.sizeof(Last), 0)
    if not ctypes.windll.user32.GetLastInputInfo(ctypes.byref(last)):
        return 0.0
    return ((ctypes.windll.kernel32.GetTickCount() - last.tick) & 0xFFFFFFFF) / 1000


def used(day):
    try:
        with open(LEDGER, encoding='utf-8') as f:
            return sum(line.startswith(day) for line in f)
    except FileNotFoundError:
        return 0


def limit():
    try:
        with open(LIMIT, encoding='utf-8') as f:
            return int(f.read().split('=')[-1])
    except (FileNotFoundError, ValueError):
        return 3


def owner_says_free():
    try:
        with open(FREE, encoding='utf-8') as f:
            return datetime.datetime.now() < datetime.datetime.strptime(f.read().strip(), '%Y-%m-%d %H:%M')
    except (FileNotFoundError, ValueError):
        return False


def refusal(why, settings, day):
    if len(why) < 20 or not any(c.isdigit() for c in why):
        return "WHY='<what is expected, with a number>' is missing: first the code, the logs and scripts/lab/frame.py"
    last = dict(s.split('=', 1) for s in settings if '=' in s)  # (the last of two wins, as in the launcher)
    for name, values in NOT_THE_PLAYERS.items():
        if last.get(name, '').lower() in values and name not in why:
            return f'{name}={last[name]} is not what the player runs; WHY must name it'
    if used(day) >= limit():
        return f'{used(day)} runs today, {limit()} is the budget: gather what is left into one run'
    return None


def main():
    name, settings = sys.argv[1], sys.argv[2:]
    why, day = os.environ.get('WHY', '').strip(), datetime.date.today().isoformat()
    no = refusal(why, settings, day)
    if no is None and not sees_the_desktop():
        no = 'this shell is not on the desktop and cannot tell whether somebody is at the PC: start it from there'
    until = time.time() + 60 * float(os.environ.get('WAIT_IDLE', '0') or 0)
    while no is None and idle_seconds() < IDLE_S and not owner_says_free():
        if time.time() >= until:
            no = f'somebody is at the PC ({idle_seconds():.0f} s since the last key or mouse, {IDLE_S} needed)'
        else:
            time.sleep(5)
    if no:
        print(f'{name}: NOT RUN, {no}')
        return 2
    with open(LEDGER, 'a', encoding='utf-8') as f:
        f.write(f"{day},{datetime.datetime.now():%H:%M},{name},{why.replace(',', ';')}\n")
    print(f'{name}: run {used(day)} of {limit()} today')
    return 0


if __name__ == '__main__':
    sys.exit(main())
