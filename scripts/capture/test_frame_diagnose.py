"""Synthetic-only tests for frame_diagnose.py (no title assets, no game)."""

from contextlib import redirect_stdout
from datetime import datetime, timezone
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import unittest

# Python -I omits the script's directory from sys.path.
sys.path.insert(0, str(Path(__file__).resolve().parent))
import frame_diagnose as diagnose


def timestamp(year: int, month: int, day: int, hour: int, minute: int, second: int) -> float:
    return datetime(year, month, day, hour, minute, second, tzinfo=timezone.utc).timestamp()


def log(at: float, message: str, level: str = "INFO") -> str:
    when = diagnose.utc_text(at)
    return f"{when}  {level} victory_gpu::frames: {message}\n"


def qpc_batch(
    emitted: float, durations: list[float], ticks: list[int],
    unix_ns: int, qpc_lo: int, qpc_hi: int, hz: int = 1_000_000,
) -> str:
    return (
        log(emitted, "frame times, ms: " + " ".join(str(x) for x in durations))
        + log(emitted + .001, f"frame ends, qpc hz={hz}: " + " ".join(map(str, ticks)))
        + log(
            emitted + .002,
            f"frame qpc utc anchor: unix_ns={unix_ns} "
            f"qpc_lo={qpc_lo} qpc_hi={qpc_hi} hz={hz}",
        )
    )


def fixture(directory: Path, *, aggregate_warning: bool = False) -> tuple[float, float]:
    start = timestamp(2026, 12, 5, 1, 0, 5)
    end = timestamp(2026, 12, 5, 1, 0, 11)
    directory.joinpath("window").write_text(f"{int(start)} {int(end)}\n", encoding="utf-8")
    directory.joinpath("t0").write_text(f"{int(start - 310)}\n", encoding="utf-8")
    run_length, windows = (15, 3) if aggregate_warning else (5, 1)
    issue = (
        f"perf drop: at=20s for={run_length}s windows={windows} target=16.7ms "
        "p50=20ms p95=30ms p99=50ms max=100ms cause=pipeline "
        "pipelines=[waited 52 ms, 0 draws dropped: worker made=yes] "
        "phases=['translating a list's calls' 15111 ms, 'a landing's job' 2301 ms] "
        "paging: disk_pages_read=700 hard_faults=120 commit_left=7.2GiB ram_free=4.1GiB "
        "system_commit=24.8GiB system_commit_limit=32.0GiB process_commit=12.3GiB process_ws=15.4GiB "
        'id="E-GPU-PERF-DROP"'
    )
    directory.joinpath("game.log").write_text(
        log(start - 5, "frame times, ms: 14.0 14.0")  # previous anchor, outside window
        + log(start, "frame times, ms: 16.667 17.0 50.0 50.1 100.0 100.1")
        + log(start + 2, issue, level="WARN")
        + log(start + 3, "the card's time by passes: all 22 kinds together: 19.8 ms a frame")
        + log(start + 5, "frame times, ms: 1.0 2.0"),
        encoding="utf-8",
    )
    directory.joinpath("paging.csv").write_text(
        '\n"(PDH-CSV 4.0)","\\\\PC\\Memory\\Pages Input/sec","\\\\PC\\Memory\\Available MBytes","\\\\PC\\Memory\\Committed Bytes"\n'
        '"12/04/2026 22:00:06.000","100.0","5000","42949672960"\n'
        '"12/04/2026 22:00:07.000","200.0","4800","44023414784"\n'
        '"12/04/2026 22:00:08.000","bad","4800","44023414784"\n'
        '"12/04/2026 22:00:09.000","300.0","4700","44023414784"\n',
        encoding="utf-8",
    )
    directory.joinpath("gpu.txt").write_text(
        "# gpu pwr gtemp mtemp sm mem enc dec jpg ofa rxpci txpci mclk pclk\n"
        "# Idx W C C % % % % % % MB/s MB/s MHz MHz\n"
        "0 115 66 - 80 17 0 0 0 0 7400 2300 10501 2700\n"
        "0 115 66 - 90 17 0 0 0 0 7600 2400 10501 2700\n",
        encoding="utf-8",
    )
    directory.joinpath("mem.txt").write_text(
        "ws 2147483648 commit 3221225472 private 1073741824 vram 536870912 shared 268435456\n",
        encoding="utf-8",
    )
    return start, end


class FrameDiagnoseTests(unittest.TestCase):
    def test_gameplay_qpc_keeps_pre_window_hitch_and_requires_final_coverage(self):
        # 10ms frames, except for a 200ms hitch during the rotating settle.
        hz = 1000
        ticks = [990]
        durations = [10.0]
        for i in range(1, 400):
            delta = 200 if i == 30 else 10
            ticks.append(ticks[-1] + delta)
            durations.append(float(delta))
        block = {"frames": durations, "qpc_ticks": ticks, "qpc_hz": hz,
                 "qpc_utc_anchor": {"unix_ns": 100 * 10**9,
                                    "qpc_lo": 1000, "qpc_hi": 1000, "hz": hz}}
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory)
            for name, value in (("gameplay-start-ns", 100 * 10**9),
                                ("gameplay-required-end-ns", 103 * 10**9),
                                ("gameplay-before-inspection-ns", 104 * 10**9)):
                (path / name).write_text(str(value))
            rows = []
            full = diagnose.gameplay_qpc(path, [block], [102, 103], rows)
            self.assertTrue(full["complete"], full)
            self.assertEqual(full["over_50_ms"], 1)
            self.assertEqual(full["max_ms"], 200.0)
            self.assertEqual(len(rows), full["count"])
            self.assertTrue(all(r["coverage_complete"] for r in rows))
            hitch = next(r for r in rows if r["frame_ms"] > 50)
            self.assertEqual(hitch["qpc_end_tick"] - hitch["qpc_start_tick"], 200)
            self.assertEqual(rows[0]["qpc_start_tick"], 990)
            short = dict(block, frames=durations[:150], qpc_ticks=ticks[:150])
            partial = []
            self.assertFalse(diagnose.gameplay_qpc(path, [short], [102, 103], partial)["complete"])
            self.assertTrue(partial and all(not r["coverage_complete"] for r in partial))
            # A missing batch inside the window must not be silently skipped.
            first = dict(block, frames=durations[:150], qpc_ticks=ticks[:150])
            last = dict(block, frames=durations[160:], qpc_ticks=ticks[160:])
            missing = {"frames": durations[150:160]}
            self.assertFalse(diagnose.gameplay_qpc(path, [first, missing, last], [102, 103])["complete"])
            before_cutoff = dict(block, frames=durations[:350], qpc_ticks=ticks[:350])
            self.assertTrue(diagnose.gameplay_qpc(path, [before_cutoff], [102, 103])["complete"])
            trailing = {"frames": [100.0], "log_at": 103.9}
            self.assertFalse(diagnose.gameplay_qpc(path, [before_cutoff, trailing], [102, 103])["complete"])

    def test_stats_preserves_existing_rank_convention(self):
        for values in ([], [12.0], [32.0, 1.0, 16.0, 16.0], list(range(101, 0, -1))):
            original = values.copy()
            report = diagnose.stats(values)
            for key, q in (("p50_ms", .5), ("p95_ms", .95), ("p99_ms", .99), ("p99_9_ms", .999)):
                self.assertEqual(report[key], diagnose.ranked(original, q))
            self.assertEqual(values, original)

    def test_exact_qpc_interval_resolves_rounded_thresholds(self):
        self.assertEqual(diagnose.exact_qpc_interval(16667, 0, 1000000, 16.7), 16.667)
        self.assertEqual(diagnose.exact_qpc_interval(50001, 0, 1000000, 50.0), 50.001)
        self.assertIsNone(diagnose.exact_qpc_interval(100000, 0, 1000000, 16.7))
        self.assertIsNone(diagnose.exact_qpc_interval(100000, None, 1000000, 16.7))

    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.folder = Path(self.tmp.name) / "synthetic_capture"
        self.folder.mkdir()
        self.start, self.end = fixture(self.folder)

    def test_strict_40_ms_limit_does_not_count_exact_boundary(self) -> None:
        values = diagnose.stats([16.667, 39.9, 40.0, 40.1, 100.0])
        self.assertEqual(values["over_40_ms"], 2)
        self.assertEqual(values["over_100_ms"], 0)

    def test_throughput_includes_hitches_and_empty_is_unavailable(self) -> None:
        values = [10.0] * 99 + [1000.0]
        self.assertAlmostEqual(diagnose.stats(values)["interval_throughput_fps"], 100000 / 1990)
        self.assertIsNone(diagnose.stats([])["interval_throughput_fps"])

    def test_powershell_bom_capture_files_match_utf8(self) -> None:
        original = diagnose.analyze(self.folder)["summary"]
        for encoding in ("utf-16", "utf-8-sig"):
            for name in ("game.log", "paging.csv", "window", "t0", "mem.txt", "gpu.txt"):
                path = self.folder / name
                with diagnose.open_capture_text(path) as stream:
                    content = stream.read()
                path.write_text(content, encoding=encoding)
            revised = diagnose.analyze(self.folder)["summary"]
            for key in ("frame_statistics", "inputs", "system_paging", "gpu_dmon"):
                self.assertEqual(revised[key], original[key], key)

    def test_sampled_gpu_memory_peak_uses_same_sample_budget_and_window(self) -> None:
        path = self.folder / "game.log"
        def sample(at, local_budget, local, shared_budget, shared):
            return log(at, f"video memory as the system counts it, with the memory line: the card's own: budget {local_budget} MB, in use {local} MB, 0 MB could still be reserved, 0 MB reserved; the PC's shared with the card: budget {shared_budget} MB, in use {shared} MB, 0 MB could still be reserved, 0 MB reserved (the layer reserves none)")
        with path.open("a", encoding="utf-8") as stream:
            stream.write(sample(self.start - 1, 100, 900, 100, 900))
            stream.write(sample(self.start + 1, 1000, 800, 2000, 500))
            stream.write(sample(self.start + 2, 2000, 900, 1000, 700))
            stream.write(sample(self.start + 3, 0, 0, 0, 0))
            stream.write(sample(self.end, 100, 999, 100, 999))
        samples = diagnose.analyze(self.folder)["summary"]["gpu_memory_samples"]
        self.assertEqual(samples["sample_count"], 3)
        self.assertEqual(samples["local_peak_sampled_mib"], 900)
        self.assertEqual(samples["local_peak_sampled_budget_percent"], 80.0)
        self.assertEqual(samples["shared_peak_sampled_mib"], 700)
        self.assertEqual(samples["shared_peak_sampled_budget_percent"], 70.0)
        self.assertIsNone(diagnose.sampled_gpu_memory(["unrelated log line"]))

    def test_frame_statistics_window_and_no_fabricated_timestamps(self) -> None:
        result = diagnose.analyze(self.folder)
        statistics = result["summary"]["frame_statistics"]
        self.assertEqual(statistics["count"], 8)
        self.assertEqual(statistics["p50_ms"], 50.0)
        self.assertEqual(statistics["p95_ms"], 100.1)
        self.assertEqual(statistics["p99_ms"], 100.1)
        self.assertEqual(statistics["p99_9_ms"], 100.1)
        self.assertEqual(statistics["over_16_667_ms"], 5)
        self.assertEqual(statistics["over_40_ms"], 4)
        self.assertEqual(statistics["over_50_ms"], 3)
        self.assertEqual(statistics["over_100_ms"], 1)
        self.assertIn("over 40 ms: 4", diagnose.report(result))
        self.assertEqual([b["frame_count"] for b in result["blocks"]], [6, 2])
        self.assertEqual([f["block_id"] for f in result["frames"]], [1] * 6 + [2] * 2)
        self.assertTrue(all(not f["frame_at_utc"] for f in result["frames"]))
        self.assertEqual(result["blocks"][0]["previous_block_log_at_utc"], diagnose.utc_text(self.start - 5))
        self.assertEqual(result["summary"]["inputs"]["t0_epoch"], int(self.start - 310))
        self.assertEqual(result["summary"]["inputs"]["post_window_memory_snapshot_gib"]["private"], 1.0)
        self.assertEqual(result["summary"]["frame_selection"]["batch_emission_fallback"], 8)
        self.assertEqual(result["summary"]["frame_selection"]["qpc_utc_estimate"], 0)

    def test_host_memory_sample_scope_and_counter_semantics(self) -> None:
        path = self.folder / "game.log"
        def sample(at, commit, ws, free, headroom, suffix=""):
            return log(at, f"memory: {commit} MB private ({ws} MB of it in memory; the PC has {free} MB free and {headroom} MB left to commit){suffix}")
        with path.open("a", encoding="utf-8") as stream:
            stream.write(sample(self.start - 1, 99999, 99999, 1, 1))
            stream.write(sample(self.start + 1, 10000, 12000, 3000, 4000,
                                "; host copies of title memory: 4 alive 100 MB; made so far: 5 upload buffers 200 MB, 4 shared buffers 150 MB, 2 card buffers 300 MB"))
            stream.write(sample(self.start + 2, 11000, 10000, 2000, 5000,
                                "; snapshot buffers kept: 2 reserving 64 MB; made so far: 8 upload buffers 250 MB"))
            stream.write(sample(self.start + 3, 0, 0, 0, 0))
            stream.write(sample(self.end, 99999, 99999, 1, 1))
        result = diagnose.analyze(self.folder)
        memory = result["summary"]["host_memory_samples"]
        self.assertEqual(memory["sample_count"], 3)
        self.assertEqual(memory["process_commit_peak_sampled_mib"], 11000)
        self.assertEqual(memory["process_working_set_peak_sampled_mib"], 12000)
        self.assertEqual(memory["physical_available_min_sampled_mib"], 2000)
        self.assertEqual(memory["commit_headroom_min_sampled_mib"], 4000)
        self.assertEqual(memory["coverage"]["process_commit_mib"], 2)
        self.assertEqual(memory["snapshot_reserved_peak_sampled_mib"], 64)
        self.assertEqual(memory["upload_created_total_mib"], 250)
        self.assertEqual(memory["coverage"]["upload_created_total_mib"], 2)
        self.assertIsNone(memory["host_texture_live_peak_sampled_mib"])
        self.assertIn("process commit peak", diagnose.report(result))
        self.assertIsNone(diagnose.sampled_host_memory(["unrelated log line"]))

    def test_host_memory_os_success_flags_distinguish_zero_from_failure(self) -> None:
        def sample(commit, ws, free, headroom, suffix=""):
            return f"memory: {commit} MB private ({ws} MB of it in memory; the PC has {free} MB free and {headroom} MB left to commit){suffix}"

        valid_zero = diagnose.sampled_host_memory([
            sample(0, 0, 0, 0, "; process_memory_ok=1 system_memory_ok=1"),
        ])
        for key in ("process_commit_peak_sampled_mib", "process_working_set_peak_sampled_mib",
                    "physical_available_min_sampled_mib", "commit_headroom_min_sampled_mib"):
            self.assertEqual(valid_zero[key], 0)
        self.assertEqual(set(valid_zero["coverage"][key] for key in (
            "process_commit_mib", "process_working_set_mib", "physical_available_mib", "commit_headroom_mib"
        )), {1})

        mixed = diagnose.sampled_host_memory([
            sample(0, 0, 0, 0, "; process_memory_ok=0 system_memory_ok=1"),
            sample(10, 20, 999, 999, "; process_memory_ok=1 system_memory_ok=0"),
            sample(0, 0, 0, 0),
            sample(11, 21, 1, 0),
        ])
        self.assertEqual(mixed["process_commit_peak_sampled_mib"], 11)
        self.assertEqual(mixed["process_working_set_peak_sampled_mib"], 21)
        self.assertEqual(mixed["physical_available_min_sampled_mib"], 0)
        self.assertEqual(mixed["commit_headroom_min_sampled_mib"], 0)
        for key in ("process_commit_mib", "process_working_set_mib",
                    "physical_available_mib", "commit_headroom_mib"):
            self.assertEqual(mixed["coverage"][key], 2)
        failed = diagnose.sampled_host_memory([
            sample(10, 20, 30, 40, "; process_memory_ok=0 system_memory_ok=0"),
        ])
        self.assertIsNone(failed["process_commit_peak_sampled_mib"])
        self.assertIsNone(failed["commit_headroom_min_sampled_mib"])

    def test_qpc_window_filters_each_frame_including_batch_emitted_after_end(self) -> None:
        start, end = self.start, self.end
        source = (
            log(start - 5, "frame times, ms: 21")
            + qpc_batch(
                start + 1, [100, 700, 300], [900_000, 1_600_000, 1_900_000],
                (int(start) + 1) * 1_000_000_000, 2_000_000, 2_000_000,
            )
            + qpc_batch(
                end + .3, [600, 350, 150], [2_500_000, 2_850_000, 3_000_000],
                int(end) * 1_000_000_000 + 300_000_000, 3_000_000, 3_000_000,
            )
            + log(end + 4, "frame times, ms: 30 31")
        )
        (self.folder / "game.log").write_text(source, encoding="utf-8")
        result = diagnose.analyze(self.folder)
        self.assertEqual([r["frame_ms"] for r in result["frames"]], [700, 300, 600])
        self.assertEqual(result["summary"]["frame_statistics"]["count"], 3)
        self.assertEqual(result["summary"]["block_count"], 2)
        selection = result["summary"]["frame_selection"]
        self.assertEqual(selection["source_batches_parsed"], 4)
        self.assertEqual(selection["selected_batches"], 2)
        self.assertEqual(selection["qpc_utc_estimate"], 3)
        self.assertEqual(selection["batch_emission_fallback"], 0)
        self.assertEqual(selection["excluded_qpc_estimate_outside_window"], 3)
        self.assertEqual([f["source_frame_ordinal_in_batch"] for f in result["frames"]], [2, 3, 1])
        self.assertEqual([f["frame_index"] for f in result["frames"]], [1, 2, 3])
        self.assertEqual([f["block_id"] for f in result["frames"]], [1, 1, 2])
        self.assertEqual([b["frame_count"] for b in result["blocks"]], [2, 1])
        self.assertEqual([b["source_frame_count"] for b in result["blocks"]], [3, 3])
        self.assertEqual(result["frames"][-1]["frame_at_utc_estimate"], diagnose.utc_text_ns(
            int(end) * 1_000_000_000 - 200_000_000
        ))
        self.assertTrue(all(f["frame_at_utc"] == "" for f in result["frames"]))
        self.assertTrue(all(f["selection_method"] == "qpc_utc_estimate" for f in result["frames"]))

    def test_qpc_window_records_bracket_ambiguous_selected_and_excluded_edges(self) -> None:
        end = self.end
        (self.folder / "game.log").write_text(
            qpc_batch(
                end + .1, [.001] * 4,
                [999_999, 1_000_000, 1_000_001, 1_000_002],
                int(end) * 1_000_000_000, 1_000_000, 1_000_002,
            ),
            encoding="utf-8",
        )
        result = diagnose.analyze(self.folder)
        self.assertEqual(result["summary"]["frame_statistics"]["count"], 2)
        self.assertEqual(result["summary"]["frame_selection"]["window_bracket_edge_ambiguous"], 3)
        self.assertEqual(result["summary"]["frame_selection"]["selected_window_bracket_edge_ambiguous"], 1)
        self.assertEqual([x["window_bracket_edge_ambiguous"] for x in result["frames"]], [False, True])
        self.assertEqual(result["blocks"][0]["qpc_anchor_bracket_ms"], .002)

    def test_collect_flights_only_for_matching_pid_and_current_run(self) -> None:
        runner = Path(self.tmp.name) / "runner"
        runner.mkdir()
        started = int(time.time()) - 20
        valid = json.dumps({"traceEvents": [{"ph": "M"}]})
        (runner / "flight-777-at-0.json").write_text(valid, encoding="utf-8")
        (runner / "flight-777-freeze-1.json").write_text(valid, encoding="utf-8")
        (runner / "flight-7778-at-0.json").write_text(valid, encoding="utf-8")
        (runner / "flight-888-at-0.json").write_text(valid, encoding="utf-8")
        stale = runner / "flight-777-at-2.json"
        stale.write_text(valid, encoding="utf-8")
        os.utime(stale, (started - 100, started - 100))
        malformed = runner / "flight-777-freeze-3.json"
        malformed.write_text('{"traceEvents": [', encoding="utf-8")
        (runner / "flight-777-at-4.json").write_text(valid, encoding="utf-8")
        (self.folder / "flight-777-at-4.json").write_text("occupied", encoding="utf-8")
        result = diagnose.collect_flights(self.folder, runner, 777, started)
        self.assertEqual(
            result["copied"],
            ["flight-777-at-0.json", "flight-777-freeze-1.json"],
        )
        self.assertEqual(result["skipped_old"], ["flight-777-at-2.json"])
        self.assertEqual(result["skipped_invalid_or_large"], ["flight-777-freeze-3.json"])
        self.assertEqual(result["skipped_conflict"], ["flight-777-at-4.json"])
        self.assertEqual(result["errors"], [])
        self.assertEqual(
            json.loads((self.folder / "flight-777-at-0.json").read_text(encoding="utf-8")),
            json.loads(valid),
        )
        self.assertFalse((self.folder / "flight-7778-at-0.json").exists())
        self.assertFalse((self.folder / "flight-888-at-0.json").exists())
        self.assertEqual(
            (self.folder / "flight-777-at-4.json").read_text(encoding="utf-8"),
            "occupied",
        )
        again = diagnose.collect_flights(self.folder, runner, 777, started)
        self.assertEqual(again["copied"], [])
        self.assertEqual(
            again["already_present"],
            ["flight-777-at-0.json", "flight-777-freeze-1.json"],
        )

    def test_collect_flights_cli_only_never_needs_game_log(self) -> None:
        runner = Path(self.tmp.name) / "runner"
        runner.mkdir()
        (self.folder / "game.log").unlink()
        (runner / "flight-432-at-0.json").write_text('{"traceEvents":[]}', encoding="utf-8")
        output = io.StringIO()
        with redirect_stdout(output):
            exit_code = diagnose.main([
                str(self.folder), "--copy-flight-only",
                "--runner-dir", str(runner), "--game-pid", "432",
                "--run-start-unix", str(int(time.time()) - 10),
            ])
        self.assertEqual(exit_code, 0)
        response = json.loads(output.getvalue())
        self.assertEqual(response["copied"], ["flight-432-at-0.json"])
        self.assertTrue((self.folder / "flight-432-at-0.json").exists())
        self.assertFalse((self.folder / "frame_diagnose").exists())
        repo = Path(diagnose.__file__).resolve().parents[2]
        with self.assertRaisesRegex(ValueError, "outside the repository"):
            diagnose.collect_flights(repo, runner, 432, int(time.time()) - 10)

    def test_standard_report_reads_fresh_exact_frame_csv_instead_of_old_batch_count(self) -> None:
        start, end = self.start, self.end
        (self.folder / "game.log").write_text(
            log(start + .1, 'switches in this process: VICTORY_CONSOLE=series-x VICTORY_LOD_SCALE=1 VICTORY_DLSS_MODE=performance VICTORY_FRAMEGEN=1 VICTORY_FRAMEGEN_X=2')
            + log(start + .2, 'rendered present intervals in batch: 2; FG-on base presents since start: 100; SDK-reported frames presented with FG since start: 100 (not measured display scanouts)')
            + qpc_batch(
                start + 1, [100, 700, 300], [900_000, 1_600_000, 1_900_000],
                (int(start) + 1) * 1_000_000_000, 2_000_000, 2_000_000,
            )
            + log(end - .2, 'rendered present intervals in batch: 2; FG-on base presents since start: 110; SDK-reported frames presented with FG since start: 112 (not measured display scanouts)')
            + qpc_batch(
                end + .3, [600, 200, 350, 150],
                [2_300_000, 2_500_000, 2_850_000, 3_000_000],
                int(end) * 1_000_000_000 + 300_000_000,
                3_000_000, 3_000_000,
            ),
            encoding="utf-8",
        )
        analysis = diagnose.analyze(self.folder)
        self.assertEqual(analysis["summary"]["frame_statistics"]["count"], 4)
        diagnose.write_outputs(analysis, self.folder / "frame_diagnose")
        script = Path(diagnose.__file__).resolve().with_name("report.py")
        process = subprocess.run(
            [sys.executable, "-I", "-B", str(script), str(self.folder)],
            capture_output=True, text=True, check=True,
        )
        output = (self.folder / "report.md").read_text(encoding="utf-8")
        self.assertIn("over 4 frames", output)
        self.assertIn("source: QPC UTC estimate for 4 frames, batch fallback for 0", output)
        self.assertIn("p99 700.0 ms", output)
        self.assertIn("frames above 40 ms: 4 of 4 (100.0%)", output)
        self.assertIn("base intervals above 16.67 ms (native 60 fps budget): 4 of 4 (100.0%)", output)
        self.assertIn("base intervals above 33.33 ms (60 displayed fps with ideal FG 2x): 4 of 4 (100.0%)", output)
        self.assertIn("| VICTORY_LOD_SCALE | not set by panel | 1 |", output)
        self.assertIn("10 base presents; 12 SDK-reported presented frames; 1.20 shown per base", output)
        self.assertIn("**Displayed-frame p99:** not measured by this capture", output)
        self.assertIn("sm 85.0", output)
        self.assertIn("rxpci 7500.0", output)
        self.assertIn("samples 2 (full-run dmon; not per-frame GPU busy)", output)
        self.assertIn("over 4 frames", process.stdout)

    def test_standard_report_preserves_legacy_log_fallback(self) -> None:
        script = Path(diagnose.__file__).resolve().with_name("report.py")
        subprocess.run(
            [sys.executable, "-I", "-B", str(script), str(self.folder)],
            capture_output=True, text=True, check=True,
        )
        output = (self.folder / "report.md").read_text(encoding="utf-8")
        self.assertIn("over 8 frames", output)
        self.assertIn("frames above 40 ms: 4 of 8 (50.0%)", output)
        self.assertIn("source: legacy batch emission log window", output)
        self.assertNotIn("base intervals above 33.33 ms", output)
        self.assertIn("**Displayed-frame p99:** not measured by this capture", output)

    def test_invalid_qpc_anchor_keeps_legacy_batch_selection_without_forged_utc(self) -> None:
        start, end = self.start, self.end
        (self.folder / "game.log").write_text(
            qpc_batch(
                start + 3, [23, 24], [1_000, 2_000],
                (int(start) + 3) * 1_000_000_000, 3_000, 3_000, hz=1_000_000,
            ).replace("qpc_hi=3000 hz=1000000", "qpc_hi=3000 hz=900000")
            + qpc_batch(
                end + .1, [42, 43], [3_000, 4_000],
                int(end) * 1_000_000_000, 4_000, 4_000,
            ).replace("qpc_hi=4000 hz=1000000", "qpc_hi=4000 hz=900000"),
            encoding="utf-8",
        )
        result = diagnose.analyze(self.folder)
        self.assertEqual([r["frame_ms"] for r in result["frames"]], [23, 24])
        self.assertEqual(result["summary"]["frame_selection"]["batch_emission_fallback"], 2)
        self.assertEqual(result["summary"]["frame_selection"]["qpc_utc_estimate"], 0)
        self.assertEqual(result["summary"]["block_count"], 1)
        self.assertTrue(all(not row["frame_at_utc_estimate"] for row in result["frames"]))
        self.assertTrue(all(row["selection_method"] == "batch_emission_fallback" for row in result["frames"]))

    def test_typeperf_local_offset_and_1hz_log_anchor_only(self) -> None:
        result = diagnose.analyze(self.folder)
        alignment = result["summary"]["paging_alignment"]
        self.assertEqual(alignment["source"], "inferred_from_window_first_sample")
        self.assertEqual(alignment["offset_minutes"], -180)
        self.assertEqual(alignment["date_order"], "mdy")
        self.assertEqual(alignment["sample_count"], 3)  # malformed third sample skipped
        self.assertEqual(result["blocks"][0]["paging_samples_in_log_anchor"], 0)
        self.assertEqual(result["blocks"][1]["paging_samples_in_log_anchor"], 3)
        self.assertEqual(result["blocks"][1]["system_pages_input_avg_per_s"], 200.0)
        self.assertEqual(result["blocks"][1]["system_available_ram_min_mib"], 4700.0)
        self.assertEqual(result["summary"]["system_paging"]["pages_input_mean_per_s"], 200.0)
        self.assertTrue(any("Unusable PDH row" in issue for issue in result["summary"]["limitations"]))

    def test_warn_provenance_and_nearby_gpu_are_not_per_frame(self) -> None:
        result = diagnose.analyze(self.folder)
        run, = result["summary"]["perf_warning_runs"]
        self.assertEqual(run["run_windows"], 1)
        self.assertEqual(run["detail_scope"], "single_5s_window_not_individual_frames")
        self.assertEqual(run["cause_reported"], "pipeline")
        self.assertEqual(run["worst_window"]["hard_faults_process"], 120)
        self.assertEqual(run["worst_window"]["disk_pages_read_system"], 700)
        self.assertEqual(run["worst_window"]["system_commit_gib"], 24.8)
        self.assertEqual(run["worst_window"]["system_commit_limit_gib"], 32.0)
        self.assertEqual(run["worst_window"]["process_commit_gib"], 12.3)
        self.assertEqual(run["worst_window"]["process_working_set_gib"], 15.4)
        old = diagnose.perf_warning("perf drop: paging: commit_left=1.5GiB", 0.0, 1)
        self.assertIsNone(old["worst_window"]["process_commit_gib"])
        self.assertIsNone(old["worst_window"]["system_commit_limit_gib"])
        self.assertEqual(run["worst_window"]["pso_wait_reported_ms"], 52)
        self.assertEqual(run["worst_window"]["phase_observations_ms"][0]["name"], "translating a list's calls")
        self.assertEqual(run["worst_window"]["phase_observations_ms"][0]["observed_ms_in_window"], 15111)
        self.assertIn("E-GPU-PERF-DROP", result["blocks"][1]["warn_ids_emitted_in_log_anchor"])
        self.assertEqual(result["blocks"][1]["gpu_timing_logged_nearby_ms_per_frame"], 19.8)
        self.assertEqual(result["summary"]["gpu_dmon"]["sm_avg"], 85)
        self.assertNotIn("hard_faults_process", result["frames"][0])
        self.assertIn("GPU dmon has no time axis", result["summary"]["timing_contract"]["gpu"])

    def test_gpu_dmon_repeated_headers_preserve_all_177_samples_and_idle_tail(self) -> None:
        base_columns = ("gpu", "pwr", "gtemp", "mtemp", "sm", "mem",
                        "enc", "dec", "jpg", "ofa", "rxpci", "txpci", "mclk", "pclk")
        reordered_columns = ("gpu", "rxpci", "txpci", "pclk", "sm", "mem",
                             "enc", "dec", "jpg", "ofa", "gtemp", "pwr", "mclk", "mtemp")
        chunks: list[str] = []
        for index in range(177):
            columns = reordered_columns if 90 <= index < 135 else base_columns
            if index in (0, 45, 90, 135, 176):
                chunks.append("# " + " ".join(columns) + "\n")
                chunks.append("# Idx W C C % % % % % % MB/s MB/s MHz MHz\n")
            idle = index == 176
            data = {
                "gpu": "0", "pwr": "45" if idle else "115",
                "gtemp": "58" if idle else "65", "mtemp": "-",
                "sm": "5" if idle else "96", "mem": "1" if idle else "16",
                "enc": "0", "dec": "0", "jpg": "0", "ofa": "0",
                "rxpci": "23" if idle else "7400", "txpci": "5" if idle else "2300",
                "mclk": "10501", "pclk": "2700",
            }
            chunks.append(" ".join(data[name] for name in columns) + "\n")
        (self.folder / "gpu.txt").write_text("".join(chunks), encoding="utf-8")
        result = diagnose.analyze(self.folder)
        gpu = result["summary"]["gpu_dmon"]
        self.assertEqual(gpu["samples"], 177)
        self.assertEqual(gpu["header_count"], 5)
        self.assertEqual(gpu["layout_changes"], 2)
        self.assertEqual(gpu["skipped_rows"], 0)
        self.assertEqual(gpu["gpu_ids"], [0])
        self.assertEqual(gpu["sm_samples"], 177)
        self.assertEqual(gpu["rxpci_samples"], 177)
        self.assertEqual(gpu["mem_samples"], 177)
        self.assertEqual(gpu["txpci_samples"], 177)
        self.assertAlmostEqual(gpu["sm_avg"], (176 * 96 + 5) / 177)
        self.assertAlmostEqual(gpu["rxpci_avg"], (176 * 7400 + 23) / 177)
        self.assertAlmostEqual(gpu["txpci_avg"], (176 * 2300 + 5) / 177)
        self.assertGreater(gpu["sm_avg"], 95)
        self.assertGreater(gpu["rxpci_avg"], 7000)
        self.assertIn("nvidia-smi dmon (177 untimestamped samples)", diagnose.report(result))

    def test_gpu_dmon_changed_layout_missing_column_is_explicitly_incomplete(self) -> None:
        (self.folder / "gpu.txt").write_text(
            "# gpu sm mem rxpci txpci\n"
            "0 80 20 6000 2500\n"
            "# gpu txpci mem sm rxpci\n"
            "0 2300 15 92 7000\n"
            "# gpu sm txpci mem\n"
            "0 99 2400 16\n",
            encoding="utf-8",
        )
        summary = diagnose.analyze(self.folder)["summary"]
        gpu = summary["gpu_dmon"]
        self.assertEqual(gpu["samples"], 3)
        self.assertEqual(gpu["sm_samples"], 3)
        self.assertEqual(gpu["txpci_samples"], 3)
        self.assertEqual(gpu["rxpci_samples"], 2)
        self.assertAlmostEqual(gpu["sm_avg"], (80 + 92 + 99) / 3)
        self.assertAlmostEqual(gpu["txpci_avg"], (2500 + 2300 + 2400) / 3)
        self.assertIsNone(gpu["rxpci_avg"])
        self.assertTrue(any(
            "GPU dmon rxpci coverage 2/3" in warning
            for warning in summary["limitations"]
        ))

    def test_optional_qpc_ticks_join_by_ordinal_but_never_become_utc(self) -> None:
        lines = (self.folder / "game.log").read_text(encoding="utf-8").splitlines(keepends=True)
        at = self.start + 5
        for index, line in enumerate(lines):
            if "frame times, ms: 1.0 2.0" in line:
                lines.insert(index + 1, log(at + .001, "frame ends, qpc hz=1000000: 4000000 4002000"))
                break
        (self.folder / "game.log").write_text("".join(lines), encoding="utf-8")
        result = diagnose.analyze(self.folder)
        self.assertEqual(result["summary"]["qpc"]["blocks_with_valid_ticks"], 1)
        self.assertEqual(result["summary"]["qpc"]["frames_with_valid_ticks"], 2)
        self.assertIsNone(result["summary"]["qpc"]["utc_anchor"])
        self.assertEqual(result["blocks"][1]["qpc_tick_count"], 2)
        self.assertEqual(result["blocks"][1]["qpc_frequency_hz"], 1000000)
        self.assertEqual(result["frames"][6]["qpc_end_tick"], 4000000)
        self.assertEqual(result["frames"][7]["qpc_end_tick"], 4002000)
        self.assertEqual(result["frames"][7]["qpc_delta_from_previous_in_block_ms"], 2.0)
        self.assertIsNone(result["frames"][6]["qpc_delta_from_previous_in_block_ms"])
        self.assertTrue(all(frame["frame_at_utc"] == "" for frame in result["frames"]))
        self.assertIsNone(result["frames"][0]["qpc_end_tick"])

    def test_bracketed_qpc_utc_anchor_estimates_but_never_forges_observed_utc(self) -> None:
        at = self.start + 5
        unix_ns = int(at) * 1_000_000_000 + 3_000_000
        source = (self.folder / "game.log").read_text(encoding="utf-8")
        insert = (
            log(at + .001, "frame ends, qpc hz=1000000: 4000000 4002000")
            + log(
                at + .003,
                f"frame qpc utc anchor: unix_ns={unix_ns} "
                "qpc_lo=4002500 qpc_hi=4002700 hz=1000000",
            )
        )
        source = source.replace(
            log(at, "frame times, ms: 1.0 2.0"),
            log(at, "frame times, ms: 1.0 2.0") + insert,
        )
        (self.folder / "game.log").write_text(source, encoding="utf-8")
        result = diagnose.analyze(self.folder)
        frames = result["frames"]
        qpc = result["summary"]["qpc"]
        self.assertEqual(qpc["blocks_with_valid_ticks"], 1)
        self.assertEqual(qpc["blocks_with_valid_utc_anchors"], 1)
        self.assertEqual(qpc["frames_with_utc_estimate"], 2)
        self.assertEqual(qpc["utc_anchor"], "per_block_bracketed_clock_sample")
        self.assertEqual(result["blocks"][1]["qpc_anchor_bracket_ms"], 0.2)
        self.assertEqual(frames[6]["frame_at_utc_estimate"], diagnose.utc_text_ns(
            int(at) * 1_000_000_000 + 400_000
        ))
        self.assertEqual(frames[7]["frame_at_utc_estimate"], diagnose.utc_text_ns(
            int(at) * 1_000_000_000 + 2_400_000
        ))
        self.assertAlmostEqual(frames[6]["utc_estimate_uncertainty_ms"], .1)
        self.assertAlmostEqual(frames[7]["utc_estimate_uncertainty_ms"], .1)
        self.assertTrue(all(not frame["frame_at_utc"] for frame in frames))
        self.assertTrue(all(not frame["frame_at_utc_estimate"] for frame in frames[:6]))
        self.assertIn("does not bound Windows wall-clock error", result["summary"]["timing_contract"]["utc_estimate_uncertainty_ms"])
        self.assertIn("NOT unknown Windows wall-clock error", diagnose.report(result))
        output = Path(self.tmp.name) / "qpc_result"
        diagnose.write_outputs(result, output)
        with (output / "frames.csv").open(encoding="utf-8", newline="") as stream:
            exported = list(diagnose.csv.DictReader(stream))
        self.assertEqual(exported[7]["frame_at_utc"], "")
        self.assertEqual(exported[7]["frame_at_utc_estimate"], frames[7]["frame_at_utc_estimate"])

    def test_invalid_or_wide_qpc_utc_bracket_never_converts_frame(self) -> None:
        at = self.start + 5
        unix_ns = int(at) * 1_000_000_000 + 3_000_000
        base = (self.folder / "game.log").read_text(encoding="utf-8")
        for anchor in (
            f"unix_ns={unix_ns} qpc_lo=4002500 qpc_hi=4002700 hz=999999",
            f"unix_ns={unix_ns} qpc_lo=4002700 qpc_hi=4002500 hz=1000000",
            f"unix_ns={unix_ns} qpc_lo=4002500 qpc_hi=4005501 hz=1000000",
            f"unix_ns={unix_ns + 180_000_000_000} qpc_lo=4002500 qpc_hi=4002700 hz=1000000",
            "unix_ns=n/a qpc_lo=4002500 qpc_hi=4002700 hz=1000000",
        ):
            source = base.replace(
                log(at, "frame times, ms: 1.0 2.0"),
                log(at, "frame times, ms: 1.0 2.0")
                + log(at + .001, "frame ends, qpc hz=1000000: 4000000 4002000")
                + log(at + .003, "frame qpc utc anchor: " + anchor),
            )
            (self.folder / "game.log").write_text(source, encoding="utf-8")
            result = diagnose.analyze(self.folder)
            self.assertEqual(result["summary"]["qpc"]["frames_with_valid_ticks"], 2)
            self.assertEqual(result["summary"]["qpc"]["frames_with_utc_estimate"], 0)
            self.assertTrue(all(not f["frame_at_utc_estimate"] for f in result["frames"]))
            self.assertTrue(any(
                "Invalid QPC UTC anchor" in note for note in result["summary"]["limitations"]
            ))

    def test_unpaired_qpc_utc_anchor_does_not_estimate_old_frame_batches(self) -> None:
        at = self.start + 5
        source = (self.folder / "game.log").read_text(encoding="utf-8")
        source += log(
            at + .001,
            f"frame qpc utc anchor: unix_ns={int(at) * 1_000_000_000} "
            "qpc_lo=1 qpc_hi=2 hz=1000000",
        )
        (self.folder / "game.log").write_text(source, encoding="utf-8")
        result = diagnose.analyze(self.folder)
        self.assertIsNone(result["summary"]["qpc"]["utc_anchor"])
        self.assertEqual(result["summary"]["qpc"]["frames_with_utc_estimate"], 0)
        self.assertTrue(any("Unpaired QPC UTC anchor" in note for note in result["summary"]["limitations"]))

    def test_qpc_wrong_count_and_nonmonotonic_ticks_are_rejected(self) -> None:
        base = (self.folder / "game.log").read_text(encoding="utf-8")
        for source in (
            "frame ends, qpc hz=1000000: 100",
            "frame ends, qpc hz=1000000: 101 100",
            "frame ends, qpc hz=0: 100 200",
            "frame ends, qpc hz=1000000: 100 nonsensical",
        ):
            at = self.start + 5
            message = log(at + .001, source)
            altered = base.replace(
                log(at, "frame times, ms: 1.0 2.0"),
                log(at, "frame times, ms: 1.0 2.0") + message,
            )
            (self.folder / "game.log").write_text(altered, encoding="utf-8")
            result = diagnose.analyze(self.folder)
            self.assertEqual(result["summary"]["qpc"]["frames_with_valid_ticks"], 0)
            self.assertTrue(any("Invalid frame QPC" in issue for issue in result["summary"]["limitations"]))
            self.assertTrue(all(frame["qpc_end_tick"] is None for frame in result["frames"]))

    def test_qpc_line_too_far_from_frame_block_does_not_attach(self) -> None:
        at = self.start + 5
        with (self.folder / "game.log").open("a", encoding="utf-8") as handle:
            handle.write(log(at + 2, "frame ends, qpc hz=1000000: 100 200"))
        result = diagnose.analyze(self.folder)
        self.assertEqual(result["summary"]["qpc"]["blocks_with_valid_ticks"], 0)
        self.assertTrue(any("too far from its frame batch" in issue for issue in result["summary"]["limitations"]))

    def test_folded_warning_detail_does_not_become_three_window_total(self) -> None:
        fixture(self.folder, aggregate_warning=True)
        run, = diagnose.analyze(self.folder)["summary"]["perf_warning_runs"]
        self.assertEqual(run["run_duration_s"], 15)
        self.assertEqual(run["run_windows"], 3)
        self.assertEqual(run["worst_window"]["hard_faults_process"], 120)
        self.assertEqual(run["detail_scope"], "worst_p95_5s_window_somewhere_in_run")
        self.assertNotIn("hard_faults_process", diagnose.analyze(self.folder)["blocks"][1])

    def test_unaligned_without_window_or_timezone_is_reported(self) -> None:
        (self.folder / "window").unlink()
        result = diagnose.analyze(self.folder)
        self.assertEqual(result["summary"]["frame_statistics"]["count"], 10)
        self.assertEqual(result["summary"]["paging_alignment"]["source"], "unaligned_missing_window_and_offset")
        self.assertTrue(all(b["paging_samples_in_log_anchor"] == 0 for b in result["blocks"]))
        self.assertEqual(result["summary"]["system_paging"]["sample_count"], 3)
        result_with_override = diagnose.analyze(self.folder, diagnose.parse_offset("-03:00"))
        self.assertEqual(result_with_override["summary"]["paging_alignment"]["source"], "explicit_offset")
        self.assertGreater(result_with_override["blocks"][-1]["paging_samples_in_log_anchor"], 0)

    def test_offset_override_with_wrong_zone_cannot_join(self) -> None:
        result = diagnose.analyze(self.folder, diagnose.parse_offset("+02:00"))
        self.assertEqual(result["summary"]["paging_alignment"]["source"], "unaligned_no_overlap")
        self.assertTrue(all(b["paging_samples_in_log_anchor"] == 0 for b in result["blocks"]))

    def test_dmy_paging_date_disambiguation_against_window(self) -> None:
        a = timestamp(2026, 12, 3, 1, 0, 5)
        (self.folder / "window").write_text(f"{int(a)} {int(a + 10)}\n", encoding="utf-8")
        (self.folder / "game.log").write_text(
            log(a, "frame times, ms: 20") + log(a + 5, "frame times, ms: 30"), encoding="utf-8"
        )
        (self.folder / "paging.csv").write_text(
            '"(PDH-CSV 4.0)","\\\\PC\\Memory\\Pages Input/sec","\\\\PC\\Memory\\Available MBytes","\\\\PC\\Memory\\Committed Bytes"\n'
            '"02/12/2026 22:00:06.000","1","500","10000000"\n', encoding="utf-8"
        )
        result = diagnose.analyze(self.folder)
        self.assertEqual(result["summary"]["paging_alignment"]["date_order"], "dmy")
        self.assertEqual(result["summary"]["paging_alignment"]["offset_minutes"], -180)
        self.assertEqual(result["blocks"][1]["paging_samples_in_log_anchor"], 1)

    def test_invalid_intervals_are_reported_and_cannot_poison_percentiles(self) -> None:
        (self.folder / "game.log").write_text(
            log(self.start, "frame times, ms: -2 nan bad 0 25 60"), encoding="utf-8"
        )
        result = diagnose.analyze(self.folder)
        self.assertEqual(result["summary"]["frame_statistics"]["count"], 2)
        self.assertEqual(result["summary"]["frame_statistics"]["p99_ms"], 60)
        self.assertEqual(len([i for i in result["summary"]["limitations"] if "Invalid frame interval" in i]), 4)

    def test_no_log_or_no_frame_times_fail_with_useful_error(self) -> None:
        (self.folder / "game.log").unlink()
        with self.assertRaisesRegex(ValueError, "Missing required game.log"):
            diagnose.analyze(self.folder)
        (self.folder / "game.log").write_text(
            log(self.start, "unrelated INFO line"), encoding="utf-8"
        )
        with self.assertRaisesRegex(ValueError, "VICTORY_FRAME_TIMES=1"):
            diagnose.analyze(self.folder)

    def test_cli_files_and_report_remain_outside_repository(self) -> None:
        output = Path(self.tmp.name) / "results"
        buffer = io.StringIO()
        with redirect_stdout(buffer):
            result = diagnose.main([str(self.folder), "--out", str(output), "--paging-utc-offset=-03:00"])
        self.assertEqual(result, 0)
        self.assertIn("p99=100.1 ms", buffer.getvalue())
        with (output / "frames.csv").open(encoding="utf-8", newline="") as stream:
            rows = list(diagnose.csv.DictReader(stream))
        with (output / "blocks.csv").open(encoding="utf-8", newline="") as stream:
            blocks = list(diagnose.csv.DictReader(stream))
        summary = json.loads((output / "summary.json").read_text(encoding="utf-8"))
        report = (output / "report.md").read_text(encoding="utf-8")
        self.assertEqual(len(rows), 8)
        self.assertEqual(len(blocks), 2)
        self.assertEqual(rows[0]["frame_at_utc"], "")
        self.assertEqual(summary["frame_statistics"]["count"], 8)
        self.assertIn("Old frame logs contain no individual timestamps", report)
        self.assertIn("hard faults", report)

    def test_paging_can_be_absent_and_other_metrics_still_work(self) -> None:
        (self.folder / "paging.csv").unlink()
        result = diagnose.analyze(self.folder)
        self.assertEqual(result["summary"]["frame_statistics"]["count"], 8)
        self.assertEqual(result["summary"]["paging_alignment"]["sample_count"], 0)
        self.assertIsNone(result["blocks"][1]["system_pages_input_avg_per_s"])


if __name__ == "__main__":
    unittest.main()
