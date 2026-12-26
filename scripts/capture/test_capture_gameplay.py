"""Offline gameplay-gate regressions; never launches the title or capture.sh."""

import hashlib
import os
from pathlib import Path
import shlex
import subprocess
import tempfile
import unittest


SCRIPT = Path(__file__).with_name("capture.sh").read_text(encoding="utf-8")
TEST_BASH = os.environ.get("VICTORY_TEST_GIT_BASH")


def section(start: str, end: str) -> str:
    return SCRIPT.split(start, 1)[1].split(end, 1)[0]


def bash(code: str, *, env: dict[str, str] | None = None) -> str:
    # The Windows 'bash' command is WSL on this PC; WSL does not automatically
    # forward arbitrary Windows environment variables. Assign them in shell.
    assignments = "".join(f"{k}={shlex.quote(v)}\n" for k, v in (env or {}).items())
    # bash.exe on Windows routes -c via WSL command-line quoting. A script
    # file preserves literal $KEYS and AWK $1/$2 for the actual runtime test.
    with tempfile.TemporaryDirectory() as directory:
        script = Path(directory) / "test.sh"
        script.write_bytes(("set -eu\n" + assignments + code + "\n").encode("utf-8"))
        result = subprocess.run(
            [TEST_BASH or "bash", linux_path(script)],
            capture_output=True,
            text=True,
            env={**os.environ, **(env or {})},
            timeout=6,
        )
        if result.returncode:
            raise AssertionError(f"bash exit {result.returncode}: {result.stderr}; stdout={result.stdout}")
        return result.stdout.strip()


NAVIGATION = (
    "navigation_keys() {"
    + section("navigation_keys() {", "# Preserve the exact scripted camera/input path")
)
WORLD = (
    "worlds() {"
    + section("worlds() {", "stop() {").rstrip()
    + "\ngameplay_status() {"
    + section("gameplay_status() {", 'note=""').rstrip()
)
LADDER_FOCUS = (
    'ladder_focus_since=""'
    + section('ladder_focus_since=""', 'note=""')
)


def fps_line(fps: float, draws: int | None) -> str:
    suffix = "" if draws is None else f", {draws} draws/frame"
    return f"INFO victory_gpu::frames: {fps:.1f} fps, {1000 / fps:.1f} ms/frame (release){suffix}"


def linux_path(path: Path) -> str:
    native = str(path)
    if len(native) > 2 and native[1:3] == ":\\":
        if TEST_BASH:
            return "/" + native[0].lower() + native[2:].replace("\\", "/")
        return "/mnt/" + native[0].lower() + native[2:].replace("\\", "/")
    return native


class CaptureGameplayTests(unittest.TestCase):
    def test_strict_preload_rejects_legacy_exit_zero_and_bad_receipts(self):
        gate = 'require_preload_receipt() {' + section('require_preload_receipt() {', 'case "${STRICT_PRELOAD:-0}"')
        self.assertEqual(SCRIPT.count('&& require_preload_receipt; then'), 2)
        with tempfile.TemporaryDirectory() as directory:
            receipt = Path(directory) / 'preload-ready.txt'
            env = {'D': linux_path(Path(directory)), 'STRICT_PRELOAD': '1'}
            check = gate + '\nif require_preload_receipt; then echo ready; else echo rejected; fi'
            self.assertEqual(bash(check, env=env), 'rejected')
            receipt.write_bytes(b'VICTORY_PRELOAD_READY_V1\nextra\n')
            self.assertEqual(bash(check, env=env), 'rejected')
            receipt.write_bytes(b'VICTORY_PRELOAD_READY_V1\n')
            self.assertEqual(bash(check, env=env), 'ready')
            receipt.unlink()
            self.assertEqual(bash(check, env={**env, 'STRICT_PRELOAD': '0'}), 'ready')

    def test_archived_reference_requires_exact_hash_and_explicit_live_release(self):
        gate = 'if [ -n "${REFERENCE_SHA256:-}" ]; then' + section(
            'if [ -n "${REFERENCE_SHA256:-}" ]; then', 'printf \'profile=%s')
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "release").mkdir()
            (root / "out").mkdir()
            payload = b"synthetic executable, never launched"
            (root / "release" / "victory.exe").write_bytes(payload)
            (root / "release" / "victory.pdb").write_bytes(b"")
            digest = hashlib.sha256(payload).hexdigest()
            common = dict(T=linux_path(root), D=linux_path(root / "out"),
                          BUILD="release", LIVE_LADDER="1", name="test", newer="new.rs")
            with self.assertRaisesRegex(AssertionError, "older than"):
                bash(gate, env={**common, "REFERENCE_SHA256": ""})
            with self.assertRaisesRegex(AssertionError, "requires a live release"):
                bash(gate, env={**common, "REFERENCE_SHA256": digest, "LIVE_LADDER": "0"})
            with self.assertRaisesRegex(AssertionError, "SHA-256 mismatch"):
                bash(gate, env={**common, "REFERENCE_SHA256": "0" * 64})
            self.assertFalse((root / "out" / "archived-reference.txt").exists())
            bash(gate, env={**common, "REFERENCE_SHA256": digest.upper()})
            self.assertIn("current_checkout_build=false", (root / "out" / "archived-reference.txt").read_text())

    def test_capture_owns_prelaunch_memory_cleaning(self):
        cleaning = section('extra+=(VICTORY_PRELOAD_AUTO=0)', 't0=$(date +%s)')
        self.assertIn('extra+=(VICTORY_CLEAN_MEMORY=0)', cleaning)
        self.assertIn('if [ "${CLEAN:-1}" != 0 ]; then', cleaning)

    def test_early_telemetry_is_opt_in_bounded_and_owned(self):
        launch = 'if [ "${EARLY_TELEMETRY:-0}" = 1 ]' + section(
            'if [ "${EARLY_TELEMETRY:-0}" = 1 ]', ': > "$L.start"')
        stop = 'stop_early_telemetry() {' + section('stop_early_telemetry() {', 'cleanup() {')
        self.assertIn('"$GAME_MAX_S"', launch)
        self.assertIn('dmon -s putcm -o DT -c "$GAME_MAX_S"', launch)
        self.assertIn('-si 1 -sc "$GAME_MAX_S"', launch)
        self.assertEqual(launch.count('early_telemetry_pids+=("$!")'), 2)
        self.assertIn('if declare -F stop_early_telemetry >/dev/null; then stop_early_telemetry; fi', SCRIPT)
        self.assertIn('stop_watchdog\nstop_early_telemetry\nwait', SCRIPT)
        mock = ('early_telemetry_pids=(123 456)\n'
                'jobs() { printf "456\\n789\\n"; }\n'
                'kill() { printf "kill %s\\n" "$1"; }\n'
                'wait() { printf "wait %s\\n" "$1"; }\n')
        # Repeated cleanup is a no-op, and unrelated/finished PIDs are not signaled.
        self.assertEqual(bash(mock + stop + '\nstop_early_telemetry\nstop_early_telemetry'),
                         'wait 123\nkill 456\nwait 456')

    def test_python_helpers_never_generate_bytecode_in_the_source_tree(self):
        # -I isolates imports; only -B also stops report.py's
        # preset_audit import from writing __pycache__ into Git.
        self.assertNotIn("python -I ", SCRIPT)
        self.assertEqual(SCRIPT.count("python -B -I "), 6)
        self.assertIn('python -B -I "$HERE/report.py" "$D"', SCRIPT)

    def test_cleanup_only_stops_original_owned_child_on_abrupt_exit(self):
        cleanup = 'cleanup() {' + section('cleanup() {', 'trap cleanup EXIT')
        self.assertIn('if declare -F kill_mine >/dev/null; then kill_mine; fi', cleanup)
        self.assertLess(cleanup.index('stop_watchdog'), cleanup.index('kill_mine'))
        self.assertLess(cleanup.index('kill_mine'), cleanup.index('rm -f "$LOCK.pid"'))
        helper = 'owned_query() {' + section('owned_query() {', 'alive() {')
        with tempfile.TemporaryDirectory() as directory:
            common = (
                'TASKS=()\nETW_STARTED=0\nLOCKED=0\n'
                + f'Q={shlex.quote(linux_path(Path(directory)))}\nme=owned-queue\n'
                + 'LOCK="$Q/capture.lock"\n'
                + 'stop_watchdog() { printf "watchdog "; }\n'
                + 'st() { :; }\n'
                + cleanup
            )
            self.assertEqual(bash(common + '\ncleanup\nprintf done'), 'watchdog done')
            self.assertEqual(
                bash(common + '\nkill_mine() { printf "owned-stop "; }\ncleanup\nprintf done'),
                'watchdog owned-stop done',
            )
        self.assertEqual(
            bash('game_pid=""\ngame_started_ticks=""\nmine="mock"\n'
                 + helper + '\nkill_mine\nprintf safe'),
            'safe',
        )

    def test_final_snapshot_and_stop_require_owned_process_identity(self):
        helper = 'owned_query() {' + section('owned_query() {', 'alive() {')
        self.assertEqual(
            bash('game_pid=""\ngame_started_ticks=""\nmine="mock"\nRW="C:\\runner"\n'
                 + helper + '\nowned_query || printf refused'),
            'refused',
        )
        query = bash(
            'game_pid=1234\ngame_started_ticks=638000000001\nmine="mock"\nRW="C:\\runner"\n'
            + helper + '\nowned_query'
        )
        self.assertIn('Get-Process -Id 1234', query)
        self.assertIn("$_.Path -eq 'C:\\runner\\victory.exe'", query)
        self.assertIn('StartTime.ToUniversalTime().Ticks -eq 638000000001', query)
        self.assertIn('owned=$(owned_query) || return 0', SCRIPT)
        self.assertIn('owned=$(owned_query) || stop "game identity missing for final measurements"', SCRIPT)
        self.assertIn('alive || stop "game exited before the final memory sample could be validated"', SCRIPT)
        self.assertIn('shot="\\$p=$owned | Where-Object MainWindowHandle', SCRIPT)
        self.assertIn('powershell -NoProfile -Command "\\$p=$owned | Select-Object -First 1;', SCRIPT)
        self.assertIn('\\$p.StartTime.ToUniversalTime().Ticks -eq $game_started_ticks', SCRIPT)

    def test_stop_and_samples_stay_pinned_when_same_path_pid_ticks_are_replaced(self):
        helper = 'owned_query() {' + section('owned_query() {', 'alive() {')
        kill = 'kill_mine() {' + section('kill_mine() {', 'alive() {')
        command = bash(
            'game_pid=1234\ngame_started_ticks=638396640000000000\nRW="C:\\runner"\n'
            + helper + '\nowned_query'
        )
        self.assertNotIn('Select-Object -First 1', command)
        self.assertIn('Get-Process -Id 1234', command)
        self.assertIn('638396640000000000', command)

        # Use in-memory fake processes, never a real game or a system PID.
        # The selected object's ID, executable and creation time must all
        # match before the script's Stop-Process would be invoked.
        for fake_pid, fake_path, fake_ticks, stops in [
            (1234, r'C:\runner\victory.exe', 638396640000000000, 1),
            (1234, r'C:\runner\victory.exe', 638396640010000000, 0),
            (5678, r'C:\runner\victory.exe', 638396640000000000, 0),
            (1234, r'C:\other\victory.exe', 638396640000000000, 0),
        ]:
            process = (
                f"[pscustomobject]@{{ Id={fake_pid}; Path='{fake_path}'; "
                f"StartTime=[DateTime]::new({fake_ticks}, [DateTimeKind]::Utc) }}"
            )
            program = (
                f'function Get-Process {{ param($Id) if ($Id -eq {fake_pid}) {{ {process} }} }}; '
                'function Stop-Process { process { "STOP" } }; '
                f'$p={command} | Select-Object -First 1; if ($p) {{ $p | Stop-Process -Force }}'
            )
            result = subprocess.run(
                ['powershell.exe', '-NoProfile', '-Command', program],
                capture_output=True, text=True, timeout=10,
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(result.stdout.count('STOP'), stops, (fake_pid, fake_path, fake_ticks))

        # stop() and cleanup must reuse the same fail-closed identity helper.
        self.assertIn('owned=$(owned_query) || return 0', kill)
        self.assertIn('kill_mine\n    copy_flights', SCRIPT)

    def test_reused_pid_with_different_creation_ticks_is_rejected(self):
        helper = 'alive() {' + section('alive() {', 'copy_flights() {')
        with tempfile.TemporaryDirectory() as directory:
            output = bash(
                'game_pid=""\ngame_started_ticks=""\n'
                + 'powershell() { printf "%s\\n" "$SAMPLE"; }\n'
                + helper
                + '\nSAMPLE="1234:638000000001"\nalive && printf "first "\n'
                + 'SAMPLE="1234:638000000002"\nif alive; then printf "bad"; else printf "rejected"; fi',
                env={'D': linux_path(Path(directory)), 'mine': 'mock process'},
            )
            self.assertEqual(output, 'first rejected')
            self.assertEqual((Path(directory) / 'game.pid').read_text().strip(), '1234')
            self.assertEqual((Path(directory) / 'game.started-ticks').read_text().strip(), '638000000001')

    def test_normal_finish_cancels_watchdog_before_waiting_for_capture_helpers(self):
        helper = 'stop_watchdog() {' + section('stop_watchdog() {', 'cleanup() {')
        output = bash(helper + '\nsleep 30 &\nwatchdog_pid=$!\nstop_watchdog\nwait\nprintf "finished"')
        self.assertEqual(output, 'finished')
        self.assertIn('kill_mine\n# The ordinary wait also includes', SCRIPT)
        self.assertIn('stop_watchdog\nstop_early_telemetry\nwait\ncopy_flights', SCRIPT)

    def test_custom_census_filter_cannot_suppress_gameplay_frame_lines(self):
        code = section('    log_filter=${CAPTURE_LOG:-warn}', '    extra+=(VICTORY_FRAME_TIMES=1')
        for supplied, expected in [
            ('warn,victory_gpu::memcensus=info',
             'warn,victory_gpu::memcensus=info,victory_gpu::frames=info,victory_gpu::flight=info'),
            ('warn,victory_gpu::frames=info', 'warn,victory_gpu::frames=info,victory_gpu::flight=info'),
            ('warn,victory_gpu::flight=info', 'warn,victory_gpu::flight=info,victory_gpu::frames=info'),
        ]:
            actual = bash('log_filter=${CAPTURE_LOG:-warn}\n' + code + '\nprintf "%s" "$log_filter"',
                          env={'CAPTURE_LOG': supplied})
            self.assertEqual(actual, expected)

    def test_game_deadline_watchdog_is_owned_and_checked_at_all_gates(self):
        self.assertIn('sleep "$GAME_MAX_S"', SCRIPT)
        self.assertIn('StartTime.ToUniversalTime()', SCRIPT)
        self.assertIn('game.started-ticks', SCRIPT)
        self.assertIn('game-deadline.txt', SCRIPT)
        cleanup = section('cleanup() {', 'trap cleanup EXIT')
        self.assertIn('stop_watchdog', cleanup)
        self.assertIn('if declare -F kill_mine >/dev/null; then kill_mine; fi', cleanup)
        self.assertIn('while :; do\n    sleep 2\n    within_game_deadline', SCRIPT)
        self.assertIn('do within_game_deadline; alive || stop', SCRIPT)
        self.assertIn('while [ $(date +%s) -lt $((from + MEASURE + 1)) ]; do\n    within_game_deadline', SCRIPT)

    def test_focus_reacquisition_keeps_independent_foreground_pid_gate(self):
        capture_focus = section("focused_before=$(focus_pid)", "from=$(date +%s)")
        self.assertIn('focus-window.ps1', capture_focus)
        self.assertIn('-GamePid "$game_pid" -CaptureDir "$W"', capture_focus)
        self.assertIn('focused_after=$(focus_pid)', capture_focus)
        self.assertIn('[ "$focused_after" = "$game_pid" ] || stop', capture_focus)

    def test_ladder_focus_gates_are_before_camera_and_fps_and_never_reactivate(self):
        self.assertIn('GAME_MAX_S=${GAME_MAX_S:-200}', SCRIPT)
        loop = section('note=""', '# The game process itself acknowledges input activation.')
        self.assertLess(loop.index('$(samples | head -1)'), loop.index('ladder_focus_acquire'))
        self.assertLess(loop.index('ladder_focus_acquire'), loop.index('gameplay_entered'))
        self.assertIn('tail -n +$((ladder_worlds_before + 1))', loop)
        self.assertLess(SCRIPT.index('ladder_focus_verify camera_start'), SCRIPT.index('> "$D/camera.trigger"'))
        self.assertLess(SCRIPT.index('ladder_focus_verify before_fps_gate 1'), SCRIPT.index('median ${fps:-0} fps'))
        self.assertLess(SCRIPT.index('ladder_focus_verify window 1'), SCRIPT.index('echo "$from $((from + MEASURE))"'))
        self.assertEqual(SCRIPT.count('\n            ladder_focus_acquire\n'), 1)
        self.assertIn('timeout 10s powershell', LADDER_FOCUS)
        self.assertIn('ladder_focus_history 1', section('built=""', 'if [ "$ETW_STARTED" = 1 ]'))

    def focus_mock(self, directory):
        return (
            LADDER_FOCUS
            + '\nD=' + shlex.quote(linux_path(Path(directory)))
            + '\nHERE=mock\nW=mock\ngame_pid=1234\ngame_started_ticks=638000000001234567\n'
            + 'within_game_deadline() { :; }\nalive() { :; }\n'
            + 'worlds() { printf "5 1000\\n5 1000\\n"; }\n'
            + 'cygpath() { printf "%s" "$2"; }\n'
            + 'focus_pid() { printf "%s" "$FRONT"; }\n'
            + 'timeout() { printf "called\\n" >> "$D/attempts"; }\n'
            + 'stop() { printf "stopped: %s" "$1"; exit 0; }\n'
        )

    def test_mock_ladder_acquires_once_and_rejects_later_focus_loss(self):
        with tempfile.TemporaryDirectory() as directory:
            code = self.focus_mock(directory) + (
                'FRONT=1234\nladder_focus_acquire\n'
                'printf "%s " "$ladder_worlds_before"\n'
                'ladder_focus_verify camera_start\nFRONT=5678\n'
                'ladder_focus_verify camera_ack\nprintf incorrectly-admitted'
            )
            self.assertEqual(bash(code), '2 stopped: game window not foreground at camera_ack')
            self.assertEqual((Path(directory) / 'attempts').read_text().splitlines(), ['called'])
            self.assertIn('foreground_pid_at_camera_start=1234',
                          (Path(directory) / 'focus-status.txt').read_text())

    def test_mock_ladder_rejects_failed_helper_or_independent_pid(self):
        for override, expected in [
            ('FRONT=1234\ntimeout() { return 1; }', 'could not acquire owned game window'),
            ('FRONT=5678', 'game window not foreground after acquisition'),
        ]:
            with self.subTest(override=override), tempfile.TemporaryDirectory() as directory:
                actual = bash(self.focus_mock(directory) + override + '\nladder_focus_acquire\nprintf bad')
                self.assertTrue(actual.startswith('stopped: ' + expected), actual)

    def test_mock_focus_history_ignores_old_rows_but_rejects_loss_and_pid_reuse(self):
        header = 'unix_ns,pid,creation_ticks,' + ','.join('x' for _ in range(10)) + ',foreground_pid\n'
        for pid, ticks, foreground, expected in [
            (1234, 638000000001234567, 1234, 'accepted'),
            (1234, 638000000001234568, 1234, 'stopped: observed foreground or process identity loss after acquisition'),
            (1234, 638000000001234567, 5678, 'stopped: observed foreground or process identity loss after acquisition'),
        ]:
            with self.subTest(ticks=ticks, foreground=foreground), tempfile.TemporaryDirectory() as directory:
                def row(stamp, pid, ticks, foreground):
                    return f'{stamp},{pid},{ticks},' + ','.join('0' for _ in range(10)) + f',{foreground}\n'
                data = header + row(1796790000000000000, 1234, 638000000001234567, 5678)
                data += row(1796790002000000000, pid, ticks, foreground)
                (Path(directory) / 'memory-series.csv').write_text(data, encoding='utf-8')
                (Path(directory) / 'window').write_text('1 2', encoding='utf-8')
                output = bash(self.focus_mock(directory) + (
                    'ladder_focus_since=1796790001000000000\n'
                    'date() { printf 1796790003; }\n'
                    'ladder_focus_history 1\nprintf accepted'
                ))
                self.assertEqual(output, expected)
                if expected != 'accepted':
                    self.assertFalse((Path(directory) / 'window').exists())
                    self.assertTrue((Path(directory) / 'window-rejected-focus').exists())

    def test_mock_missing_focus_samples_fail_closed_before_measurement(self):
        with tempfile.TemporaryDirectory() as directory:
            output = bash(self.focus_mock(directory) + (
                'ladder_focus_since=1796790001000000000\n'
                'ladder_focus_history 1\nprintf bad'
            ))
            self.assertEqual(output, 'stopped: no recent owned foreground sample')

    @unittest.skipUnless(os.name == "nt", "PowerShell Windows foreground test")
    def test_focus_helper_refuses_unowned_process_without_markers(self):
        helper = Path(__file__).with_name("focus-window.ps1")
        with tempfile.TemporaryDirectory() as directory:
            result = subprocess.run(
                ["powershell.exe", "-NoProfile", "-ExecutionPolicy", "Bypass",
                 "-File", str(helper), "-GamePid", "1", "-CaptureDir", directory],
                capture_output=True, text=True,
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("NO_CAPTURE_MARKERS", result.stderr)

    @unittest.skipUnless(os.name == "nt", "PowerShell Windows identity test")
    def test_focus_helper_rejects_same_pid_path_with_different_ticks(self):
        helper = Path(__file__).with_name("focus-window.ps1")
        with tempfile.TemporaryDirectory() as directory:
            d = Path(directory)
            (d / "game.pid").write_text("1234", encoding="ascii")
            (d / "t0").write_text("1796790000", encoding="ascii")
            (d / "game.started-ticks").write_text("638000000001234567", encoding="ascii")
            actual = str(d / "victory.exe").replace("'", "''")
            program = (
                "function Get-Process { param($Id) "
                f"[pscustomobject]@{{ Id=1234; Path='{actual}'; "
                "StartTime=[DateTime]::new(638000000001234568, [DateTimeKind]::Utc) } }; "
                f"& '{helper}' -GamePid 1234 -CaptureDir '{d}'"
            )
            result = subprocess.run(["powershell.exe", "-NoProfile", "-Command", program],
                                    capture_output=True, text=True, timeout=10)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("WRONG_PROCESS_CREATION_TICKS", result.stderr)

    def test_camera_only_prepends_navigation_without_changing_camera(self):
        out = bash(
            NAVIGATION + '\nprintf "%s" "$KEYS"',
            env={"KEYS": "50-370:L", "KEYS_UNTIL": "15", "NAVIGATE": "1"},
        )
        self.assertEqual(out, "5-8:Enter,10-13:Enter,15-18:Enter,50-370:L")

    def test_existing_navigation_is_not_duplicated(self):
        out = bash(
            NAVIGATION + '\nprintf "%s" "$KEYS"',
            env={"KEYS": "5-8:Enter,50-370:L", "NAVIGATE": "1"},
        )
        self.assertEqual(out, "5-8:Enter,50-370:L")

    def test_explicit_navigation_disable_keeps_camera_only(self):
        out = bash(
            NAVIGATION + '\nprintf "%s" "$KEYS"',
            env={"KEYS": "50-370:L", "NAVIGATE": "0"},
        )
        self.assertEqual(out, "50-370:L")

    def status(self, draws: list[int | None], fps: list[float] | None = None,
               *, recent: bool = False) -> str:
        with tempfile.TemporaryDirectory() as d:
            log = Path(d) / "game.log"
            log.write_bytes((
                "\n".join(fps_line(f, draw) for f, draw in zip(fps or [30.0] * len(draws), draws)) + "\n"
            ).encode("utf-8"))
            # The real function requires a marker older than the active log.
            marker = Path(str(log) + ".start")
            marker.write_text("", encoding="utf-8")
            os.utime(marker, (1, 1))
            return bash(
                WORLD + ('\nworlds | gameplay_recent' if recent else '\nworlds | gameplay_status'),
                env={"L": linux_path(log), "WORLD_DRAWS": "1000", "WORLD_SETTLE": "6"},
            )

    def test_menu_with_thirteen_draws_is_not_gameplay(self):
        self.assertEqual(self.status([6, 9, 13, 13, 13, 13, 13, 13]), "wait")

    def test_six_consecutive_eight_thousand_draw_world_samples_pass(self):
        self.assertEqual(self.status([6, 13, 8038, 8010, 8090, 8050, 8075, 8040]), "steady")

    def test_menu_after_gameplay_revokes_permission_to_measure(self):
        self.assertEqual(self.status([8000] * 6 + [13]), "wait")

    def test_missing_draw_counts_are_not_treated_as_gameplay(self):
        self.assertEqual(self.status([None] * 8), "wait")

    def test_unstable_world_is_not_ready(self):
        self.assertEqual(
            self.status([8000] * 6, [30, 30, 30, 30, 20, 40]),
            "wait",
        )

    def test_camera_spinning_world_stays_valid_at_measurement_start(self):
        self.assertEqual(
            self.status([8000, 8100, 8050, 8400, 7900, 8200],
                        [30, 31, 27, 34, 28, 32], recent=True),
            "world",
        )
        self.assertEqual(
            self.status([8000] * 6 + [13], recent=True), "wait",
        )

    def test_ladder_camera_starts_only_after_two_world_samples(self):
        for rows, expected in [
            ("60 13\n60 13\n", "wait"),
            ("60 13\n25 8000\n", "wait"),
            ("25 8000\n35 8100\n", "world"),
            ("25 8000\n35 8100\n60 13\n", "wait"),
        ]:
            self.assertEqual(bash(WORLD + '\nprintf %s ' + shlex.quote(rows) + ' | gameplay_entered'), expected)
        self.assertIn('camera_at + ${CAMERA_SETTLE:-30}', SCRIPT)
        self.assertIn('capture camera trigger activated', SCRIPT)

    def test_ladder_retention_tolerates_one_low_draw_sample(self):
        for rows, expected in [
            ("60 13\n60 13\n", "wait"),
            ("25 8000\n35 8100\n4 780\n", "world"),
            ("25 8000\n35 8100\n60 13\n60 13\n", "wait"),
        ]:
            self.assertEqual(bash(WORLD + '\nprintf %s ' + shlex.quote(rows) + ' | gameplay_retained'), expected)


if __name__ == "__main__":
    unittest.main()
