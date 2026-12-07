"""The recorder must cover the requested window, not merely emit many rows."""

import csv
from datetime import datetime, timedelta
from pathlib import Path
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))
from display_diagnose import diagnose


class WindowCoverageTests(unittest.TestCase):
    def check(self, seconds: float) -> dict:
        with tempfile.TemporaryDirectory() as folder:
            csv_path = Path(folder) / "present.csv"
            window = Path(folder) / "window"
            start = datetime(2026, 12, 6, 12, 0, 0)
            window.write_text(f"{int(start.timestamp())} {int(start.timestamp()) + 60}\n")
            columns = ["Application", "ProcessID", "SwapChainAddress", "PresentMode",
                       "TimeInDateTime", "MsBetweenPresents", "MsBetweenDisplayChange"]
            with csv_path.open("w", encoding="utf-8", newline="") as stream:
                writer = csv.DictWriter(stream, fieldnames=columns)
                writer.writeheader()
                for i in range(round(seconds * 60)):
                    moment = start + timedelta(milliseconds=i * 1000 / 60)
                    writer.writerow({
                        "Application": "victory.exe", "ProcessID": 1234,
                        "SwapChainAddress": "0xABC", "PresentMode": "Hardware: Independent Flip",
                        "TimeInDateTime": moment.strftime("%Y-%m-%d %H:%M:%S.%f") + "000",
                        "MsBetweenPresents": "16.6667", "MsBetweenDisplayChange": "16.6667",
                    })
            return diagnose(csv_path, pid=1234, window_file=window, foreground_confirmed=True)

    def test_many_events_over_two_seconds_dont_qualify_sixty_second_window(self) -> None:
        report = self.check(2)
        self.assertGreater(report["display_change_intervals"]["count"], 100)
        self.assertEqual(report["display_change_coverage"], 1.0)
        self.assertLess(report["selection"]["capture_window_coverage"], 0.05)
        self.assertIsNone(report["qualified_display_p99_ms"])
        self.assertTrue(any("requested capture window" in r for r in report["qualification_reasons"]))

    def test_full_sixty_second_window_qualifies_when_focus_is_attested(self) -> None:
        report = self.check(60)
        self.assertGreater(report["selection"]["capture_window_coverage"], 0.99)
        self.assertEqual(report["qualified_display_p99_ms"], 16.6667)


if __name__ == "__main__":
    unittest.main()
