"""One report of a capture.sh run: fps, where the frame's time goes on the
layer's threads, the card's time per command, the PC's counters and the CPU
profile, in report.md beside the files."""
import csv, datetime, glob, json, math, os, re, statistics, subprocess, sys
from pathlib import Path
# capture.sh and its regression suite invoke this script with Python -I.
# Import only its trusted sibling; never depend on the caller's PYTHONPATH.
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from preset_audit import native60_core_status, read_process_switches
from frame_diagnose import text_lines, open_capture_text, sampled_gpu_memory

D = sys.argv[1]
NORMAL = (140, 182)   # seconds after the start: plain play (old runs)
TIMED = (190, 245)    # the card timed per command (old runs)
ansi = re.compile(r'\x1b\[[0-9;]*m')
lines = []
for raw in text_lines(Path(D) / 'game.log', 'utf-8'):
    s = ansi.sub('', raw.rstrip('\n'))
    m = re.match(r'(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d+)Z\s+(\w+)\s+(\S+): (.*)', s)
    if m:
        t = datetime.datetime.fromisoformat(m.group(1) + '+00:00').timestamp()
        lines.append((t, m.group(2), m.group(3), m.group(4)))
    elif lines:
        lines.append((lines[-1][0], '', '', s))
start = lines[0][0] if lines else 0
window_scope = 'legacy time ranges; gameplay window not verified'
# capture.sh writes the measured window (seconds since 1970) once the world
# held still; the card's times are read in the same one.
try:
    with open_capture_text(Path(D) / 'window') as stream:
        a, b = (int(x) for x in stream.read().split())
    if a >= b:
        raise ValueError('invalid window order')
    NORMAL = TIMED = (a - start, b - start)
    window_scope = 'capture-declared measurement window'
except (OSError, ValueError):
    pass
def window(w):
    return [l for l in lines if w[0] <= l[0] - start < w[1]]
def last(w, needle):
    hit = [l[3] for l in window(w) if needle in l[3]]
    return hit[-1] if hit else '(none)'
out = []
p = out.append
p('# Capture %s\n' % os.path.basename(D))
p('Window scope: %s.\n' % window_scope)
hash_file = os.path.join(D, 'binary-sha256.txt')
if os.path.isfile(hash_file):
    digest = open(hash_file, encoding='utf-8', errors='replace').read().split()
    if digest and re.fullmatch(r'[0-9a-fA-F]{64}', digest[0]):
        p('Build SHA-256: `%s` (from this capture copy)\n' % digest[0])
keys_file = os.path.join(D, 'scripted-keys.txt')
if os.path.isfile(keys_file):
    p('Scripted input: `%s`\n' % open(keys_file, encoding='utf-8', errors='replace').read().strip()[:600])
crash = [l[3] for l in lines if re.search(r'unhandled exception|DEVICE_REMOVED|device removed|panicked', l[3])]
p('**Crash/device loss:** %s\n' % (crash[0][:200] if crash else 'none'))
fps = [float(x) for l in window(NORMAL) for x in re.findall(r'([\d.]+) fps, [\d.]+ ms/frame', l[3])]
if fps:
    p('## Frame rate (%d-%d s after the log began)\nmedian **%.1f fps** (%.0f ms), min %.1f, max %.1f, %d samples\n' % (
        NORMAL[0], NORMAL[1], statistics.median(fps), 1000 / statistics.median(fps), min(fps), max(fps), len(fps)))
else:
    p('## Frame rate\nno samples in the window (not in the world?)\n')
intervals = [float(x) for l in window(NORMAL) if l[3].startswith('frame times, ms: ') for x in l[3][17:].split()]
interval_source = 'legacy batch emission log window; frames in boundary batches are uncertain'
analysed = None
# FRAME_DIAGNOSE=1 creates these BEFORE report.py runs. A verified, fresh frame
# export selects individual QPC->UTC estimates [window start,end), including
# frames from a batch emitted after the window; do not regress to 1600 on the
# standard report when the diagnostic CSV correctly contains 1740.
try:
    meta_path = os.path.join(D, 'frame_diagnose', 'summary.json')
    frame_path = os.path.join(D, 'frame_diagnose', 'frames.csv')
    log_path = os.path.join(D, 'game.log')
    win_path = os.path.join(D, 'window')
    if os.path.getmtime(meta_path) < max(os.path.getmtime(log_path), os.path.getmtime(win_path)):
        raise ValueError('outdated per-frame summary')
    if os.path.getmtime(frame_path) < max(os.path.getmtime(log_path), os.path.getmtime(win_path)):
        raise ValueError('outdated per-frame CSV')
    with open(meta_path, encoding='utf-8') as f:
        analysed = json.load(f)
    with open_capture_text(Path(win_path)) as f:
        expected_window = [int(v) for v in f.read().split()]
    if (analysed.get('schema_version') != 1
            or analysed.get('capture') != os.path.basename(os.path.normpath(D))
            or analysed.get('inputs', {}).get('window_epoch') != expected_window):
        raise ValueError('capture or window mismatch')
    with open(frame_path, newline='', encoding='utf-8') as f:
        exact = [float(row['frame_ms']) for row in csv.DictReader(f)]
    if len(exact) != analysed['frame_statistics']['count'] or not exact:
        raise ValueError('CSV count mismatch')
    intervals = exact
    estimated = analysed.get('frame_selection', {}).get('qpc_utc_estimate', 0)
    fallback = analysed.get('frame_selection', {}).get('batch_emission_fallback', 0)
    interval_source = ('QPC UTC estimate for %d frames, batch fallback for %d; '
                       'wall clock uncertainty not bounded' % (estimated, fallback))
except (OSError, KeyError, ValueError, TypeError, csv.Error):
    analysed = None  # Older captures and runs without FRAME_DIAGNOSE retain original output.
ft = sorted(intervals)
def pct(samples, q):
    return samples[min(len(samples) - 1, int(q * len(samples)))]
summary = 'no frame times'
if ft:
    summary = 'frame p50 %.1f ms (%.1f fps), p95 %.1f ms, p99 %.1f ms, max %.1f ms over %d frames' % (
        pct(ft, .5), 1000 / pct(ft, .5), pct(ft, .95), pct(ft, .99), ft[-1], len(ft))
    p('frame times (%d-%d s): %s\nsource: %s\n' % (
        NORMAL[0], NORMAL[1], summary, interval_source))
    if all(math.isfinite(v) and v > 0 for v in ft):
        p('Base interval throughput: %.2f fps (includes hitches; not displayed FPS).\n' % (1000 * len(ft) / math.fsum(ft)))
    p('frames above 40 ms: %d of %d (%.1f%%)\n' % (
        sum(frame > 40.0 for frame in ft), len(ft),
        100 * sum(frame > 40.0 for frame in ft) / len(ft)))
    over_native = sum(frame > 1000 / 60 for frame in ft)
    p('base intervals above 16.67 ms (native 60 fps budget): %d of %d (%.1f%%)\n' % (
        over_native, len(ft), 100 * over_native / len(ft)))
# The panel file is the requested configuration; the process says what it
# inherited after the launcher applied defaults and overrides. Report both
# instead of assuming a capture used the user's saved preset.
settings_line = next((l[3] for l in lines if l[3].startswith('switches in this process: ')), '')
applied = read_process_switches(settings_line)
panel_path = os.path.join(D, 'panel-settings.txt')
panel = {}
if os.path.isfile(panel_path):
    for row in open(panel_path, encoding='utf-8', errors='replace'):
        row = row.strip()
        if row.startswith('VICTORY_') and '=' in row:
            key, value = row.split('=', 1)
            panel[key] = value
if panel or applied:
    p('## Effective frame settings')
    keys = ('VICTORY_CONSOLE', 'VICTORY_NATIVE_1440P', 'VICTORY_DLSS',
            'VICTORY_DLSS_MODE', 'VICTORY_DLSS_PRESET', 'VICTORY_REFLEX',
            'VICTORY_LOD_SCALE', 'VICTORY_FRAME_INTERVAL_MS',
            'VICTORY_FRAMEGEN', 'VICTORY_FRAMEGEN_X', 'VICTORY_FRAME_GEN')
    p('| Setting | Saved panel | Process log |')
    p('|---|---|---|')
    for key in keys:
        p('| %s | %s | %s |' % (key, panel.get(key, 'not set by panel'), applied.get(key, 'unavailable')))
    mismatches = [key for key in keys if key in panel and applied.get(key) != panel[key]]
    if mismatches:
        p('**Overrides relative to saved panel:** ' + ', '.join(mismatches)
          + '; compare against the *requested* capture preset; differences from the panel alone do not invalidate a controlled baseline.')
    if panel and not applied:
        p('**Runtime settings not logged:** panel-settings.txt alone cannot certify applied values.')
    core_status, core_issues = native60_core_status(applied)
    p('**Native60 core runtime configuration:** ' + core_status
      + ' (Series X, 1440p, DLSS Performance m, LOD 1, both FG paths off; not proof of image quality, FPS, focus or scanout).')
    for issue in core_issues:
        p('- ' + issue)
    p('**Full Series X fidelity:** NOT CERTIFIED by the core switch line (water/light and scene appearance require separate evidence).')
    p('')
if ft and applied.get('VICTORY_FRAMEGEN') == '1' and applied.get('VICTORY_FRAMEGEN_X') == '2':
    # Even with two displayed frames per render, the base stream must keep
    # below two 60 Hz refresh periods. This is not displayed-frame timing.
    slow_base = sum(frame > 1000 / 30 for frame in ft)
    p('base intervals above 33.33 ms (60 displayed fps with ideal FG 2x): '
      '%d of %d (%.1f%%); SDK FG cannot repair this base cadence\n' % (
          slow_base, len(ft), 100 * slow_base / len(ft)))
# FG's reported output and the base presents are different counts. Neither
# is a DXGI displayed-scanout trace; never multiply the native FPS by FG_X.
fg_totals = []
fg_re = re.compile(r'FG-on base presents since start: (\d+); SDK-reported frames presented with FG since start: (\d+)')
for l in window(NORMAL):
    match = fg_re.search(l[3])
    if match:
        fg_totals.append((int(match.group(1)), int(match.group(2))))
if len(fg_totals) >= 2:
    base = fg_totals[-1][0] - fg_totals[0][0]
    shown = fg_totals[-1][1] - fg_totals[0][1]
    p('SDK FG sample between first and last frame batches in window: %d base presents; %d SDK-reported presented frames; %.2f shown per base (not DXGI scanout). Native frame-time statistics above count only base intervals.\n' % (
        base, shown, shown / base if base > 0 else 0.0))
p('**Displayed-frame p99:** not measured by this capture. SDK frame counts '
  'do not provide scanout timestamps; verify focused-window output using '
  'DXGI/ETW scanout or an equivalent display-present trace.\n')
if len(intervals) > 1:
    changes = sorted(abs(after - before) for before, after in zip(intervals, intervals[1:]))
    p('change between consecutive frame intervals: p50 %.1f ms, p95 %.1f ms over %d pairs\n' % (
        pct(changes, .5), pct(changes, .95), len(changes)))
# Freezes: only completed frames count (the watchdog also writes "frozen"
# and "still frozen" lines, so counting those repeats it). Phase by the freeze's
# start: boot before 10 s, load until the first fps line with 1000 or more
# draws a frame, world after that.
world_at = None
for l in lines:
    m = re.search(r'[\d.]+ fps, [\d.]+ ms/frame.*?(\d+) draws/frame', l[3])
    if m and int(m.group(1)) >= 1000:
        world_at = l[0] - start
        break
frz = []
for l in lines:
    m = re.match(r"freeze(?: over)?: the frame took (\d+) ms; (?:seen every \d+ ms in|threads' time by phase): (.*)", l[3])
    if not m:
        continue
    dur = int(m.group(1))
    t0 = l[0] - start - dur / 1000
    ph = 'boot' if t0 < 10 else 'load' if world_at is None or t0 < world_at else 'world'
    body = re.split(r'; \d+ hard page faults|; thread \d+(?: \([^)]*\))? [\d]+ ms of CPU', m.group(2))[0]
    named = {}
    for n, ms in re.findall(r"(?:^|(?<=: )|(?<=, ))'(.+?)' (\d+) ms", body):
        named[n] = max(named.get(n, 0), int(ms))
    frz.append((t0, dur, ph, sorted(named.items(), key=lambda x: -x[1])[:3]))
counts = dict((k, sum(1 for f in frz if f[2] == k)) for k in ('boot', 'load', 'world'))
p('## Freezes (%d completed frames: boot %d, load %d, world %d)' % (len(frz), counts['boot'], counts['load'], counts['world']))
p('world starts at %s s (first fps line with 1000 or more draws/frame)\n' % ('%.0f' % world_at if world_at is not None else 'never'))
for t0, dur, ph, top in frz:
    p('- %s at %.0f s, %d ms: %s' % (ph, t0, dur, '; '.join("'%s' %d ms" % x for x in top) or '(no named phase)'))
wft = [float(x) for l in lines if world_at is not None and l[0] - start >= world_at and l[3].startswith('frame times, ms: ') for x in l[3][17:].split()]
if wft:
    p('\nframes from world start to the end of the log: %d over 100 ms, %d over 250 ms, of %d' % (
        sum(1 for x in wft if x > 100), sum(1 for x in wft if x > 250), len(wft)))
draws = [int(x) for l in window(NORMAL) for x in re.findall(r'(\d+) draws/frame', l[3])]
if not draws and world_at is not None:
    draws = [int(x) for l in lines if l[0] - start >= world_at for x in re.findall(r'(\d+) draws/frame', l[3])]
med_draws = statistics.median(draws) if draws else None
scene = ''
if med_draws is not None:
    p('median draws/frame in the window: %.0f' % med_draws)
    try:
        base = float(os.environ['BASE_DRAWS'])
        if abs(med_draws - base) > 0.10 * base:
            scene = ' OTHER SCENE (draws %.0f vs base %.0f, >10%% off)' % (med_draws, base)
            p('**other scene: %.0f draws against the base %.0f, more than 10 %% off; do not compare the times**' % (med_draws, base))
    except (KeyError, ValueError):
        pass
p('')
p('## Where the frame goes (layer threads, per frame)')
for needle in ['preparing per frame, the submitting thread', 'of the waiting for the card in settles',
               'waited for flights, per frame', 'the relay per frame', 'submissions prepared by a thread of ours',
               'shader writes looked for on the CPU', 'steps done on the card instead']:
    p('- ' + last(NORMAL, needle)[:900])
# The flight recorder's line (one a second, every build): where the card's time goes without a timing run.
# Its "our sends" runs from the end of the send before, so it holds the waits ahead of our list too;
# only what is stamped inside that list is work of ours.
FLIGHT = re.compile(
    r'flight: ([\d.]+) fps over [\d.]+ s; card [\d.]+ ms/frame \([\d.]+ submissions: title lists ([\d.]+) ms, '
    r'title compute queue ([\d.]+) ms, own lists \(present\) ([\d.]+) ms, our sends ([\d.]+) ms, fetch ([\d.]+) ms\), '
    r'of which DLSS ([\d.]+) ms.*?in the list of our sends ([\d.]+) ms.*?; ([\d.]+) ms/frame idle between sends')
flights = [[float(x) for x in m.groups()] for m in (FLIGHT.match(l[3]) for l in window(NORMAL)) if m]
p('\n## The card by the flight recorder (means of %d lines in the window, stamped frames only)' % len(flights))
if flights:
    fps, title, compute, present, sends, fetch, dlss, inside, idle = (statistics.mean(c) for c in zip(*flights))
    p('- frame %.1f ms; title lists %.2f ms (DLSS %.2f of them), title compute lists %.2f, present %.2f, fetch %.2f'
      % (1000 / fps, title, dlss, compute, present, fetch))
    p('- our sends %.2f ms, of them %.2f inside our list and the rest waiting ahead of it; idle between sends %.2f'
      % (sends, inside, idle))
else:
    p('- (none: no flight line in the window; capture.sh asks for victory_gpu::flight=info)')
p('\n## Memory')
for needle in ['the card: ', 'memory: ', 'memory in blocks', "host copies in the card's memory", 'the copies made hold']:
    p('- ' + last(NORMAL, needle)[:600])
p('\n## The card\'s time per command (timed, %d-%d s)' % TIMED)
by = [l[3] for l in window(TIMED) if "the card's time by" in l[3]]
# the last full block
blocks, cur = [], []
for l in by:
    if 'all ' in l and 'kinds together' in l and cur:
        blocks.append(cur); cur = []
    cur.append(l)
if cur: blocks.append(cur)
for l in (blocks[-1] if blocks else ['(none: no timing line in the window; diagnostics builds time the card with TIMING=lists, lite or 1, release builds have no timing)']):
    p('- ' + l.strip()[:700])
slow = {}
for l in window(TIMED):
    m = re.search(r'slow list command, ([\d.]+) ms: (.*)', l[3])
    if m:
        k = re.sub(r'0x[0-9a-f]+', '#', m.group(2))[:160]
        n, ms = slow.get(k, (0, 0.0)); slow[k] = (n + 1, ms + float(m.group(1)))
if slow:
    p('\nslowest commands of lists over 50 ms (count, total ms):')
    for k, (n, ms) in sorted(slow.items(), key=lambda x: -x[1][1])[:15]:
        p('- %4d  %8.1f ms  %s' % (n, ms, k))
tl = sorted(glob.glob(os.path.join(D, 'timeline*.txt')))
p('\n## Timeline (3 frames): %s' % (os.path.basename(tl[0]) if tl else 'none written'))
if tl:
    p('```'); p(''.join(open(tl[0], encoding='utf-8', errors='replace').readlines()[:120])); p('```')
p('\n## GPU (nvidia-smi dmon)')
gpu_verified = analysed.get('gpu_dmon') if analysed else None
if gpu_verified:
    measurements = []
    for key in ('sm', 'mem', 'rxpci', 'txpci'):
        value = gpu_verified.get(key + '_avg')
        measurements.append('%s %s' % (
            key, 'unavailable (incomplete coverage)' if value is None else '%.1f' % value))
    p('%s | samples %d (full-run dmon; not per-frame GPU busy)' % (
        ' | '.join(measurements), gpu_verified['samples']))
else:
    try:
        rows = [r.split() for r in open(os.path.join(D, 'gpu.txt')) if r.strip() and not r.startswith('#')]
        hdr = [h for h in open(os.path.join(D, 'gpu.txt')).readline().lstrip('#').split()]
        cols = list(zip(*rows))
        p(' | '.join('%s %s' % (h, round(statistics.mean(float(x) for x in c if x not in '-'), 1)) for h, c in zip(hdr, cols) if all(x != '-' for x in c) and h != 'gpu'))
    except Exception as e:
        p('(no data: %s)' % e)
memory_samples = sampled_gpu_memory(l[3] for l in window(NORMAL))
if memory_samples:
    p('DXGI segment-memory sampled maxima in log window: local %d MiB, shared %d MiB (%d observations, not continuous peaks).' % (
        memory_samples['local_peak_sampled_mib'], memory_samples['shared_peak_sampled_mib'], memory_samples['sample_count']))
else:
    p('DXGI segment-memory peaks unavailable: no samples in log window.')
p('\n## PC (typeperf, averages)')
try:
    with open_capture_text(Path(D) / 'paging.csv', newline='') as stream:
        rows = [r for r in csv.reader(stream) if len(r) > 3]
    for i, h in enumerate(rows[0][1:], 1):
        v = [float(r[i]) for r in rows[1:] if r[i].strip()]
        if v:
            name = h.split(chr(92))[-1]; obj = h.split(chr(92))[-2]
            val = statistics.mean(v)
            p('- %s %s: %s' % (obj, name, ('%.0f MB' % val) if 'MBytes' in name else ('%.0f MB' % (val / 2**20)) if 'Bytes' in name or 'Working' in name else '%.1f' % val))
except Exception as e:
    p('(no data: %s)' % e)
p('\n## CPU profile / hard faults')
etl = os.path.join(D, 'cpu.etl')
if os.path.exists(etl):
    p('Legacy 15 s CPU sample and wait stacks (cpu.etl):')
    samply = os.path.expanduser(r'~\.cache\samply\bin\samply.exe')
    js = os.path.join(D, 'cpu.json.gz')
    subprocess.run([samply, 'import', etl, '-s', '--unstable-presymbolicate', '-o', js], capture_output=True)
    r = subprocess.run([sys.executable, '-I', os.path.join(os.path.dirname(__file__), 'prof.py'), js, 'victory',
                        os.path.join(D, 'victory.exe')],
                       capture_output=True, text=True)
    p('```'); p('\n'.join(r.stdout.splitlines()[:60])); p('```')
elif os.path.exists(os.path.join(D, 'cpu-hardfault.etl')):
    p('ETW CPU, hard-fault stacks and DXGI presents: cpu-hardfault.etl (inspect by PID in WPA).')
    p('Check etw-hardfault-status.txt, start/stop logs and lost events; no causal frame attribution is calculated here.')
elif os.path.exists(os.path.join(D, 'etw-hardfault-status.txt')):
    try:
        status = open(os.path.join(D, 'etw-hardfault-status.txt'), encoding='utf-8', errors='replace').read()
        p('ETW requested but no cpu-hardfault.etl: ' + status.replace('\n', '; ')[:500])
    except OSError as e:
        p('ETW status unavailable: %s' % e)
else:
    p('no trace (the admin prompt was not accepted?)')
text = '\n'.join(out)
open(os.path.join(D, 'report.md'), 'w', encoding='utf-8').write(text)
gpu = re.search(r'all \d+ kinds together: ([\d.]+) ms a frame', text)
# One line to stdout: the result of the run at a glance.
mem = ''
try:
    v = dict(zip(*[iter(open(os.path.join(D, 'mem.txt'), encoding='utf-8', errors='replace').read().split())] * 2))
    gb = lambda k: float(v[k].replace(',', '.')) / 2**30
    mem = '; RAM %.1f GB in use (%s private), %.1f GB committed; VRAM %.1f GB (+%.1f GB of PC memory mapped)' % (gb('ws'), ('%.1f GB' % gb('private')) if 'private' in v else '?', gb('commit'), gb('vram'), gb('shared'))
except Exception:
    pass
print('%s: %s%s; card %s ms/frame; freezes %d (boot %d, load %d, world %d)%s; crash: %s' % (os.path.basename(D), summary, mem,
      gpu.group(1) if gpu else '?', len(frz), counts['boot'], counts['load'], counts['world'], scene, crash[0][:80] if crash else 'none'))
