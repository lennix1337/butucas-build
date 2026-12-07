"""API-only PresentMon must never become a display qualification."""

import csv
from datetime import datetime, timedelta
from pathlib import Path
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))
from presentmon_api_diagnose import diagnose, EvidenceError


class ApiOnlyTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.path = Path(self.temp.name) / "api.csv"

    def create(self, count=120, *, second_chain=False, invalid=False, clock_shift_hours=0):
        start = datetime(2026, 12, 6, 12, 0, 0)
        columns = ["Application", "ProcessID", "SwapChainAddress", "CPUStartDateTime", "FrameTime"]
        with self.path.open("w", newline="", encoding="utf-8") as file:
            writer = csv.DictWriter(file, fieldnames=columns)
            writer.writeheader()
            for i in range(count):
                writer.writerow({"Application": "victory.exe", "ProcessID": "1234",
                                 "SwapChainAddress": "0xDEF" if second_chain and i == 50 else "0xABC",
                                 "CPUStartDateTime": (start + timedelta(hours=clock_shift_hours, milliseconds=20*i)).strftime("%Y-%m-%d %H:%M:%S.%f") + "000",
                                 "FrameTime": "NA" if invalid and i == 5 else "20"})

    def test_success_is_strictly_api_only(self):
        self.create()
        report = diagnose(self.path, pid=1234)
        self.assertEqual(report["rows"], 120)
        self.assertEqual(report["cpu_present_start_intervals_ms"]["p95_ms"], 20.0)
        self.assertIsNone(report["qualified_display_p99_ms"])
        self.assertIn("UNMEASURED", report["display_status"])
        self.assertFalse(report["collector_clock_calibrated"])

    def test_missing_rows_and_wrong_pid_fail(self):
        self.create(100)
        with self.assertRaisesRegex(EvidenceError, "INSUFFICIENT"):
            diagnose(self.path, pid=1234)
        with self.assertRaisesRegex(EvidenceError, "fewer than two"):
            diagnose(self.path, pid=4444)

    def test_mixed_chain_and_invalid_frame_fail(self):
        self.create(second_chain=True)
        with self.assertRaisesRegex(EvidenceError, "swap-chain"):
            diagnose(self.path, pid=1234)
        self.create(invalid=True)
        with self.assertRaisesRegex(EvidenceError, "FrameTime"):
            diagnose(self.path, pid=1234)

    def test_short_recording_cannot_cover_long_window(self):
        self.create(120)
        start = datetime(2026, 12, 6, 12, 0, 0)
        marker = Path(self.temp.name) / "window"
        marker.write_text(f"{int(start.timestamp())} {int(start.timestamp()) + 60}\n")
        with self.assertRaisesRegex(EvidenceError, "INCOMPLETE_API_WINDOW"):
            diagnose(self.path, pid=1234, window_file=marker)

    def test_three_hour_csv_clock_shift_requires_both_collector_anchors(self):
        self.create(150, clock_shift_hours=-3)
        start = datetime(2026, 12, 6, 12, 0, 0)
        marker = Path(self.temp.name) / "window"
        marker.write_text(f"{int(start.timestamp())} {int(start.timestamp()) + 3}\n")
        begun_ms = int((start - timedelta(milliseconds=100)).timestamp() * 1000)
        ended_ms = int((start + timedelta(seconds=3, milliseconds=100)).timestamp() * 1000)
        with self.assertRaisesRegex(EvidenceError, "both collector"):
            diagnose(self.path, pid=1234, window_file=marker, collector_start_unix_ms=begun_ms)
        with self.assertRaisesRegex(EvidenceError, "fewer than two"):
            diagnose(self.path, pid=1234, window_file=marker)
        result = diagnose(self.path, pid=1234, window_file=marker,
                          collector_start_unix_ms=begun_ms, collector_stop_unix_ms=ended_ms)
        self.assertEqual(result["rows"], 150)
        self.assertEqual(result["collector_clock_shift_seconds"], 10800)
        self.assertTrue(result["collector_clock_calibrated"])
        self.assertGreater(result["window_time_coverage"], 0.95)
        self.assertEqual(result["cpu_present_start_intervals_ms"]["p95_ms"], 20)
        self.assertIsNone(result["qualified_display_p99_ms"])

    def test_uncalibrated_non_quarter_hour_shift_is_rejected(self):
        self.create(150, clock_shift_hours=-3)
        start = datetime(2026, 12, 6, 12, 0, 0)
        marker = Path(self.temp.name) / "window"
        marker.write_text(f"{int(start.timestamp())} {int(start.timestamp()) + 3}\n")
        begun_ms = int((start - timedelta(milliseconds=100)).timestamp() * 1000) + 217000
        ended_ms = int((start + timedelta(seconds=3, milliseconds=100)).timestamp() * 1000) + 217000
        with self.assertRaisesRegex(EvidenceError, "UNVERIFIED_CPU_PRESENT_CLOCK"):
            diagnose(self.path, pid=1234, window_file=marker,
                     collector_start_unix_ms=begun_ms, collector_stop_unix_ms=ended_ms)


if __name__ == "__main__":
    unittest.main()
