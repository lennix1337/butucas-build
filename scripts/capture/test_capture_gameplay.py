"""Offline gameplay-gate regressions; never launches the title or capture.sh."""

import os
from pathlib import Path
import shlex
import subprocess
import tempfile
import unittest


SCRIPT = Path(__file__).with_name("capture.sh").read_text(encoding="utf-8")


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
            ["bash", linux_path(script)],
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


def fps_line(fps: float, draws: int | None) -> str:
    suffix = "" if draws is None else f", {draws} draws/frame"
    return f"INFO victory_gpu::frames: {fps:.1f} fps, {1000 / fps:.1f} ms/frame (release){suffix}"


def linux_path(path: Path) -> str:
    native = str(path)
    if len(native) > 2 and native[1:3] == ":\\":
        return "/mnt/" + native[0].lower() + native[2:].replace("\\", "/")
    return native


class CaptureGameplayTests(unittest.TestCase):
    def test_python_helpers_never_generate_bytecode_in_the_source_tree(self):
        # -I isolates imports; only -B also stops report.py's
        # preset_audit import from writing __pycache__ into Git.
        self.assertNotIn("python -I ", SCRIPT)
        self.assertEqual(SCRIPT.count("python -B -I "), 4)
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
        self.assertIn('stop_watchdog\nwait\ncopy_flights', SCRIPT)

    def test_custom_census_filter_cannot_suppress_gameplay_frame_lines(self):
        code = section('    log_filter=${CAPTURE_LOG:-warn}', '    extra+=(VICTORY_FRAME_TIMES=1')
        for supplied, expected in [
            ('warn,victory_gpu::memcensus=info', 'warn,victory_gpu::memcensus=info,victory_gpu::frames=info'),
            ('warn,victory_gpu::frames=info', 'warn,victory_gpu::frames=info'),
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


if __name__ == "__main__":
    unittest.main()
