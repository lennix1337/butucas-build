"""Synthetic QPC traces: offline parser never assumes queue idle or scanout."""

from pathlib import Path
import tempfile
import unittest

from gpu_pass_diagnose import diagnose, read_log, write_report


class GpuPassDiagnoseTests(unittest.TestCase):
    def fixture(self, content: str) -> tuple[Path, tempfile.TemporaryDirectory]:
        temp = tempfile.TemporaryDirectory()
        log = Path(temp.name) / "game.log"
        log.write_text(content, encoding="utf-8")
        return log, temp

    def test_pairs_qpc_and_preserves_frame_ownership_uncertainty(self):
        log, temp = self.fixture("""2026-12-06T12:00:00Z INFO victory_gpu::frames: frame times, ms: 10.0 20.0 30.0
2026-12-06T12:00:00Z INFO victory_gpu::frames: frame ends, qpc hz=1000: 1100 1120 1150
2026-12-06T12:00:00Z INFO victory_gpu::gpu_pass: gpu pass v1 kind=part queue=direct frame_hint=55 label=dlss start_qpc=1110 end_qpc=1115 qpc_hz=1000 gpu_ticks=50 block=2
2026-12-06T12:00:00Z INFO victory_gpu::gpu_pass: gpu pass v1 kind=send queue=direct frame_hint=54 label=title_direct start_qpc=0 end_qpc=1130 qpc_hz=1000 block=4
2026-12-06T12:00:00Z INFO victory_gpu::gpu_pass: gpu pass v1 kind=gap queue=direct frame_hint=0 label=host_list_uncovered start_qpc=1118 end_qpc=1125 qpc_hz=1000 selected=longest_8_uncovered
""")
        self.addCleanup(temp.cleanup)
        rows, summary = diagnose(log)
        self.assertEqual([r["qpc_frame_index"] for r in rows], [2, 3, 3])
        self.assertEqual(rows[0]["duration_ms"], 5.0)
        self.assertEqual(rows[0]["frame_hint"], 55)
        self.assertEqual(rows[1]["scope"], "end_only_no_gpu_duration")
        self.assertIsNone(rows[1]["duration_ms"])
        self.assertEqual(rows[2]["scope"], "uncovered_between_host_lists_not_proven_queue_idle")
        self.assertEqual(rows[2]["frame_window_status"], "crosses_cpu_frame_boundary")
        self.assertIsNone(summary["queue_idle_proven_ms"])
        self.assertEqual(summary["groups"]["direct/part/dlss"]["p95_ms"], 5.0)
        out = Path(temp.name) / "outside"
        write_report(rows, summary, out)
        self.assertIn("queue_idle_proven_ms", (out / "gpu_pass_summary.json").read_text())
        self.assertEqual((out / "gpu_passes.csv").read_text().count("\n"), 4)

    def test_rejects_inconsistent_frame_frequency_and_invalid_pass(self):
        log, temp = self.fixture("""frame times, ms: 10.0 10.0
frame ends, qpc hz=1000: 1000 1010
frame times, ms: 10.0
frame ends, qpc hz=2000: 1020
gpu pass v1 kind=part queue=direct frame_hint=2 label=dlss start_qpc=0 end_qpc=1015 qpc_hz=1000
gpu pass v1 kind=part queue=direct frame_hint=2 label=dlss start_qpc=1002 end_qpc=1009 qpc_hz=1000
""")
        self.addCleanup(temp.cleanup)
        ticks, hz, events, errors = read_log(log)
        self.assertEqual(ticks, [1000, 1010])
        self.assertEqual(hz, 1000)
        self.assertEqual(len(events), 1)
        self.assertEqual(len(errors), 2)
        rows, summary = diagnose(log)
        self.assertEqual(len(rows), 1)
        self.assertEqual(rows[0]["frame_window_status"], "within_recorded_window")
        self.assertEqual(len(summary["issues"]), 2)

    def test_does_not_fabricate_timing_without_qpc(self):
        log, temp = self.fixture("""frame times, ms: 30.0
gpu pass v1 kind=part queue=direct frame_hint=1 label=dlss start_qpc=1000 end_qpc=1010 qpc_hz=1000
""")
        self.addCleanup(temp.cleanup)
        with self.assertRaisesRegex(ValueError, "No valid frame QPC boundaries"):
            diagnose(log)


if __name__ == "__main__":
    unittest.main()
