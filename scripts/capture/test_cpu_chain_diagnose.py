"""Synthetic tests only; no game, live WPR, title bytes or installed drivers."""

from __future__ import annotations

import csv
from datetime import datetime, timezone
import json
from pathlib import Path
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))
import cpu_chain_diagnose as cpu


BASE = "2026-12-06T04:35:48.000000Z"


def xline(*values: object) -> str:
    from io import StringIO
    buf = StringIO()
    csv.writer(buf).writerow(values)
    return buf.getvalue()


def frames_fixture(folder: Path) -> None:
    source = folder / "frame_diagnose"
    source.mkdir()
    (source / "summary.json").write_text(
        json.dumps({"schema_version": 1, "capture": folder.name,
                    "frame_statistics": {"p95_ms": 30.0}}), encoding="utf-8"
    )
    fields = ["frame_index", "block_id", "frame_ms", "frame_at_utc_estimate",
              "utc_estimate_uncertainty_ms", "selection_method", "qpc_end_tick",
              "qpc_delta_from_previous_in_block_ms", "qpc_frequency_hz",
              "window_bracket_edge_ambiguous"]
    with (source / "frames.csv").open("w", newline="", encoding="utf-8") as file:
        writer = csv.DictWriter(file, fields)
        writer.writeheader()
        for i in range(3):
            writer.writerow({
                "frame_index": i + 1, "block_id": 1 if i < 2 else 2,
                "frame_ms": 10, "frame_at_utc_estimate":
                    cpu.utc(cpu.epoch_us(BASE) + (i + 1) * 10000),
                "utc_estimate_uncertainty_ms": 0.0001,
                "selection_method": "qpc_utc_estimate",
                "qpc_end_tick": 100000 + (i + 1) * 10000,
                "qpc_delta_from_previous_in_block_ms": "10.01",
                "qpc_frequency_hz": 1000000, "window_bracket_edge_ambiguous": False,
            })
    (folder / "game.pid").write_text("4321\n", encoding="ascii")


def cswitch(us: int, old_pid: int, old_tid: int, old_state: str,
            new_pid: int, new_tid: int, reason: str = "Executive") -> str:
    return xline("CSwitch", us, f"victory.exe ({new_pid})", new_tid, 10, -1, 0, 0,
                 f"victory.exe ({old_pid})", old_tid, 10, -1,
                 old_state, reason, "NonSwap", 0, 0)


def ready(us: int, tid: int, pid: int = 4321) -> str:
    return xline("ReadyThread", us, f"victory.exe ({pid})", 900,
                 f"victory.exe ({pid})", tid, "Unwait", 0, 0)


def hardfault(us: int, pid: int, size: int) -> str:
    return xline("HardFault", us, f"victory.exe ({pid})", 101,
                 "0x1000", 0, size, 1000, "file", "pagefile.sys")


class CpuChainTests(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.capture = Path(self.tmp.name) / "capture"
        self.capture.mkdir()
        frames_fixture(self.capture)

    def test_trace_start_and_loss_are_not_rounded_to_wpr_start_second(self) -> None:
        info = ("Start time (UTC) : 2026/12/06:04:35:48.0406209\n"
                "End time (UTC) : 2026/12/06:04:36:05.1216925\n"
                "Total # Lost Events : 0\nTotal # Lost Buffers : 0\n")
        start, losses = cpu.trace_header(info)
        self.assertEqual(start, cpu.epoch_us("2026-12-06T04:35:48.040620Z"))
        self.assertEqual(losses, {"events": 0, "buffers": 0})
        with self.assertRaises(ValueError):
            cpu.trace_header(info.replace("Total # Lost Events : 0\n", ""))
        with self.assertRaises(ValueError):
            cpu.epoch_us("2026-12-06T04:35:48")  # no UTC

    def test_xperf_rows_ignore_header_stacks_and_parse_routed_events(self) -> None:
        lines = [
            "BeginHeader\n",
            "CSwitch, TimeStamp, NewProcess, NewTid\n",
            "EndHeader\n",
            xline("Stack", 1, 101),
            cswitch(1000, 4321, 101, "Waiting", 999, 888),
            ready(2000, 101),
            hardfault(2500, 4321, 4096),
        ]
        self.assertEqual([r[0] for r in cpu.rows(lines)],
                         ["CSwitch", "ReadyThread", "HardFault"])

    def test_scheduling_split_across_frames_and_fault_pid(self) -> None:
        frames, summary = cpu.read_frames(self.capture)
        t0 = cpu.epoch_us(BASE)
        names = {101: "victory-submit"}
        chain = cpu.Chain(frames, t0, t0 + 30000, 4321, names)
        events = [
            cswitch(3000, 4321, 101, "Waiting", 999, 888, "WrAlertByThreadId"),
            ready(8000, 101),
            cswitch(9000, 999, 888, "Ready", 4321, 101),
            cswitch(12000, 4321, 101, "Waiting", 999, 888),
            hardfault(15000, 999, 4096),  # other process excluded
            hardfault(15000, 4321, 8192),
            ready(17000, 101),
            cswitch(21000, 999, 888, "Ready", 4321, 101),
        ]
        for event in events:
            chain.feed(next(cpu.rows([event])))
        chain.finish()
        self.assertAlmostEqual(frames[0]["blocked_submit_ms"], 5.0)
        self.assertAlmostEqual(frames[0]["ready_submit_ms"], 1.0)
        self.assertAlmostEqual(frames[1]["blocked_submit_ms"], 5.0)
        self.assertAlmostEqual(frames[1]["ready_submit_ms"], 3.0)
        self.assertAlmostEqual(frames[2]["ready_submit_ms"], 1.0)
        self.assertAlmostEqual(frames[0]["running_submit_ms"], 1.0)
        self.assertAlmostEqual(frames[1]["running_submit_ms"], 2.0)
        self.assertEqual([f["hard_faults"] for f in frames], [0, 1, 0])
        self.assertEqual(frames[1]["hard_fault_bytes"], 8192)
        self.assertAlmostEqual(chain.wait_reasons["WrAlertByThreadId"], 5.0)
        out = cpu.analysis(frames, chain, {"pid": 4321}, {"events": 0, "buffers": 0}, summary)
        self.assertEqual(out["etw_fully_covered_frames"], 3)
        self.assertEqual(out["decision"], "NO-GO")
        self.assertEqual(out["etw_hard_faults_in_qpc_frames"], 1)
        self.assertEqual(out["etw_hard_faults_by_thread_role"], {"submit": 1})
        self.assertEqual(len(out["blocks"]), 2)
        folder = self.capture / "cpu_chain_diagnose"
        cpu.write(out, frames, folder)
        with (folder / "frames.csv").open(encoding="utf-8") as file:
            self.assertEqual(len(list(csv.DictReader(file))), 3)
        self.assertIn("NO-GO", (folder / "report.md").read_text(encoding="utf-8"))

    def test_translation_wall_and_etw_faults_share_covered_frame_rows(self) -> None:
        frames, _ = cpu.read_frames(self.capture)
        start = cpu.epoch_us(BASE)
        chain = cpu.Chain(frames, start, start + 25000, 4321, {})
        chain.feed(next(cpu.rows([hardfault(15000, 4321, 8192)])))
        chain.finish()
        events = [{"ph": "i", "name": "present: QPC/TSC anchor", "ts": t,
                   "args": {"qpc_tick": t + 100000, "tsc_bracket_ticks": 10}}
                  for t in (10000, 20000, 30000)]
        threads = ["victory-list-0", "victory-list-1"]
        for i, name in enumerate(threads, 1):
            events.append({"ph": "M", "tid": i, "name": "thread_name", "args": {"name": name}})
            events.extend({"ph": "i", "tid": i, "ts": t} for t in (10000, 30000))
            events.append({"ph": "X", "tid": i, "name": "translating a list's calls",
                           "ts": 10000 + 2000 * i, "dur": 5000})
        trace = {"traceEvents": events, "otherData": {"ticks_per_second": 2500000000,
                                                     "qpc_ticks_per_second": 1000000}}
        flight = self.capture / "flight-4321-freeze-0.json"
        flight.write_text(json.dumps(trace), encoding="utf-8")
        frame_csv = self.capture / "frame_diagnose" / "frames.csv"
        result = cpu.join_translation(flight, frame_csv, frames, 4321, threads)
        self.assertEqual(result["frames_with_etw_and_flight"], 1)
        self.assertEqual([f.get("translation_observed_wall_ms") for f in frames], [None, 7.0, None])
        self.assertEqual([f["hard_faults"] for f in frames], [0, 1, 0])
        with self.assertRaisesRegex(ValueError, "capture PID"):
            cpu.join_translation(flight, frame_csv, frames, 1234, threads)

    def test_wait_without_ready_event_is_not_assumed_blocked(self) -> None:
        frames, _ = cpu.read_frames(self.capture)
        t0 = cpu.epoch_us(BASE)
        chain = cpu.Chain(frames, t0, t0 + 30000, 4321, {101: "victory-submit"})
        for item in (cswitch(3000, 4321, 101, "Waiting", 999, 888),
                     cswitch(9000, 999, 888, "Ready", 4321, 101)):
            chain.feed(next(cpu.rows([item])))
        self.assertEqual(frames[0]["blocked_submit_ms"], 0.0)
        self.assertEqual(frames[0]["ready_submit_ms"], 0.0)

    def test_running_or_ready_threads_are_not_relabelled_title(self) -> None:
        self.assertEqual(cpu.role(""), "unidentified")
        self.assertEqual(cpu.role("DirectStorage Worker"), "unidentified")
        self.assertEqual(cpu.role("victory-list-5"), "list")
        self.assertEqual(cpu.role("victory-heap-sync"), "heap_sync")
        frames, _ = cpu.read_frames(self.capture)
        t0 = cpu.epoch_us(BASE)
        chain = cpu.Chain(frames, t0, t0 + 10000, 4321, {})
        chain.feed(next(cpu.rows([cswitch(1000, 4321, 202, "Ready", 999, 888)])))
        chain.feed(next(cpu.rows([cswitch(5000, 999, 888, "Ready", 4321, 202)])))
        self.assertEqual(frames[0]["ready_unidentified_ms"], 4.0)
        self.assertEqual(frames[0]["ready_submit_ms"], 0.0)

    def test_window_boundary_and_mixed_qpc_quality(self) -> None:
        frames, _ = cpu.read_frames(self.capture)
        t0 = cpu.epoch_us(BASE)
        chain = cpu.Chain(frames, t0 + 5000, t0 + 25000, 4321, {})
        chain.point(t0 + 4999, 4096)
        chain.point(t0 + 5000, 4096)
        chain.point(t0 + 25000, 4096)
        chain.slice(t0 - 5000, t0 + 15000, "ready_submit_ms")
        chain.finish()
        self.assertEqual([f["hard_faults"] for f in frames], [1, 0, 0])
        self.assertEqual([f["etw_covered_ms"] for f in frames], [5, 10, 5])
        self.assertEqual([f["ready_submit_ms"] for f in frames], [5, 5, 0])
        source = self.capture / "frame_diagnose" / "frames.csv"
        content = source.read_text(encoding="utf-8")
        source.write_text(content.replace("qpc_utc_estimate", "batch_emission_fallback"),
                          encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "No usable UTC"):
            cpu.read_frames(self.capture)

    def test_nonmonotonic_and_unanchored_trace_rejected(self) -> None:
        frames, _ = cpu.read_frames(self.capture)
        t0 = cpu.epoch_us(BASE)
        chain = cpu.Chain(frames, t0, t0 + 30000, 4321, {})
        chain.feed(next(cpu.rows([hardfault(20000, 4321, 4096)])))
        with self.assertRaisesRegex(ValueError, "not chronological"):
            chain.feed(next(cpu.rows([hardfault(10000, 4321, 4096)])))

    def test_flight_thread_names_only_not_timestamps(self) -> None:
        data = {"traceEvents": [
            {"ph": "M", "name": "thread_name", "tid": 101,
             "args": {"name": "victory-submit"}},
            {"ph": "X", "name": "submit: asking the write watch",
             "tid": 101, "ts": 100000, "dur": 10000},
        ]}
        (self.capture / "flight-4321-at-3.json").write_text(json.dumps(data), encoding="utf-8")
        self.assertEqual(cpu.thread_names(self.capture, 4321), {101: "victory-submit"})

    def test_full_offline_command_with_exported_etw_text(self) -> None:
        # A dump is a synthetic capture, never a recording process or live game.
        dump = self.capture / "events.txt"
        dump.write_text(
            "BeginHeader\nHardFault, TimeStamp, Process, ThreadID\nEndHeader\n"
            + cswitch(12000, 4321, 101, "Waiting", 999, 888)
            + hardfault(15000, 4321, 4096)
            + ready(17000, 101)
            + cswitch(19000, 999, 888, "Ready", 4321, 101),
            encoding="utf-8",
        )
        output = self.capture / "offline"
        result = cpu.run(self.capture, output, dump, BASE)
        self.assertEqual(result["etw_hard_faults_in_qpc_frames"], 1)
        self.assertEqual(result["etw_fully_covered_frames"], 3)
        self.assertEqual(result["decision"], "NO-GO")
        self.assertTrue((output / "blocks.csv").exists())


if __name__ == "__main__":
    unittest.main()
