"""Synthetic PresentMon coverage tests. Never launch the title or a recorder."""

import csv
from datetime import datetime, timedelta
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))
import display_diagnose as display


FIELDS = [
    "Application", "ProcessID", "SwapChainAddress", "PresentMode",
    "TimeInDateTime", "MsBetweenPresents", "MsBetweenDisplayChange",
]


def sample_rows(n: int = 110, *, mode: str = "Hardware: Independent Flip") -> list[dict]:
    first = datetime(2026, 12, 2, 15, 35, 51)
    return [
        {
            "Application": "victory.exe", "ProcessID": "21712",
            "SwapChainAddress": "0x123456", "PresentMode": mode,
            # PresentMon emits seven to nine fractional digits and does not
            # zero-pad its month/day in some versions.
            "TimeInDateTime": (first + timedelta(milliseconds=16.667 * i)).strftime("%Y-%m-%d %H:%M:%S.%f") + "000",
            "MsBetweenPresents": "16.667",
            "MsBetweenDisplayChange": "16.667",
        }
        for i in range(n)
    ]


class DisplayDiagnoseTests(unittest.TestCase):
    def test_statistics_reuses_order_without_mutating_samples(self) -> None:
        for values in ([], [12.0], [32.0, 1.0, 16.0, 16.0], list(range(101, 0, -1))):
            original = values.copy()
            report = display.statistics(values)
            for key, q in (("p50_ms", .5), ("p95_ms", .95), ("p99_ms", .99)):
                self.assertEqual(report[key], display.percent(original, q))
            self.assertEqual(values, original)

    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.csv_file = Path(self.tmp.name) / "presentmon.csv"

    def write_rows(self, rows: list[dict], *, fields: list[str] = FIELDS) -> None:
        with self.csv_file.open("w", encoding="utf-8", newline="") as stream:
            writer = csv.DictWriter(stream, fieldnames=fields)
            writer.writeheader()
            for row in rows:
                writer.writerow({name: row[name] for name in fields})

    def test_full_independent_flip_window_with_operator_focus(self) -> None:
        rows = sample_rows()
        self.write_rows(rows)
        report = display.diagnose(self.csv_file, foreground_confirmed=True)
        self.assertEqual(report["selection"]["rows"], 110)
        self.assertEqual(report["selection"]["boundary_row_discarded"], 1)
        self.assertEqual(report["display_change_intervals"]["count"], 109)
        self.assertEqual(report["host_dxgi_present_intervals"]["count"], 109)
        self.assertEqual(report["qualified_display_p99_ms"], 16.667)
        self.assertEqual(report["display_change_coverage"], 1.0)
        self.assertEqual(report["qualification_reasons"], [])
        self.assertIn("not raw hardware scanout", report["source"])

    def test_no_focus_evidence_does_not_qualify(self) -> None:
        self.write_rows(sample_rows())
        report = display.diagnose(self.csv_file)
        self.assertEqual(report["display_change_intervals"]["p99_ms"], 16.667)
        self.assertIsNone(report["qualified_display_p99_ms"])
        self.assertTrue(any("foreground" in why for why in report["qualification_reasons"]))

    def test_composed_mode_is_not_title_specific_scanout(self) -> None:
        self.write_rows(sample_rows(mode="Composed: Flip"))
        report = display.diagnose(self.csv_file, foreground_confirmed=True)
        self.assertEqual(report["display_change_intervals"]["count"], 109)
        self.assertIsNone(report["qualified_display_p99_ms"])
        self.assertTrue(any("not confirmed independent flip" in why for why in report["qualification_reasons"]))

    def test_sdk_generated_counts_are_not_backfilled_when_samples_missing(self) -> None:
        rows = sample_rows()
        for i in range(1, len(rows), 4):
            rows[i]["MsBetweenDisplayChange"] = "NA"
        rows[15]["MsBetweenDisplayChange"] = "NaN"
        rows[16]["MsBetweenDisplayChange"] = "-1"
        self.write_rows(rows)
        report = display.diagnose(self.csv_file, foreground_confirmed=True)
        self.assertLess(report["display_change_coverage"], 0.80)
        self.assertIsNone(report["qualified_display_p99_ms"])
        self.assertTrue(any("95%" in why for why in report["qualification_reasons"]))
        self.assertEqual(
            report["missing_display_change_intervals"],
            109 - report["display_change_intervals"]["count"],
        )

    def test_too_few_rows_cannot_support_a_p99_claim(self) -> None:
        self.write_rows(sample_rows(15))
        report = display.diagnose(self.csv_file, foreground_confirmed=True)
        self.assertIsNone(report["qualified_display_p99_ms"])
        self.assertEqual(report["display_change_intervals"]["count"], 14)

    def test_mixed_process_or_swapchain_rejected_without_selection(self) -> None:
        rows = sample_rows(110)
        rows.extend({**r, "ProcessID": "21999"} for r in sample_rows(110))
        rows.sort(key=lambda r: r["TimeInDateTime"])
        self.write_rows(rows)
        with self.assertRaisesRegex(display.EvidenceError, "streams"):
            display.diagnose(self.csv_file)
        report = display.diagnose(self.csv_file, pid=21712, foreground_confirmed=True)
        self.assertEqual(report["selection"]["pid"], 21712)
        self.assertEqual(report["display_change_intervals"]["count"], 109)

    def test_mixed_mode_is_not_blended(self) -> None:
        rows = sample_rows()
        rows[50]["PresentMode"] = "Composed: Flip"
        self.write_rows(rows)
        with self.assertRaisesRegex(display.EvidenceError, "present mode changed"):
            display.diagnose(self.csv_file)

    def test_skip_and_duration_do_not_include_first_cross_boundary_sample(self) -> None:
        self.write_rows(sample_rows(200))
        report = display.diagnose(
            self.csv_file,
            skip_seconds=1.0, duration_seconds=1.5, foreground_confirmed=True,
        )
        self.assertGreater(report["selection"]["rows"], 85)
        self.assertEqual(report["display_change_intervals"]["count"], report["selection"]["rows"] - 1)
        self.assertEqual(report["selection"]["skip_seconds"], 1.0)

    def test_runner_window_selects_only_gameplay_measurement_rows(self) -> None:
        rows = sample_rows(300)
        self.write_rows(rows)
        start = datetime(2026, 12, 2, 15, 35, 52)
        window = Path(self.tmp.name) / "window"
        window.write_text(f"{int(start.timestamp())} {int(start.timestamp()) + 3}\n", encoding="utf-8")
        report = display.diagnose(self.csv_file, window_file=window, foreground_confirmed=True)
        self.assertEqual(report["selection"]["capture_window_epoch"],
                         (int(start.timestamp()), int(start.timestamp()) + 3))
        self.assertGreater(report["display_change_intervals"]["count"], 100)
        self.assertLess(report["display_change_intervals"]["count"], 200)
        with self.assertRaisesRegex(display.EvidenceError, "cannot be combined"):
            display.diagnose(self.csv_file, window_file=window, skip_seconds=1)

    def test_runner_window_fails_closed_on_empty_or_malformed_input(self) -> None:
        self.write_rows(sample_rows())
        window = Path(self.tmp.name) / "window"
        for payload in ("", "1", "4 3", "garbage tokens", "1 2 3"):
            window.write_text(payload, encoding="utf-8")
            with self.assertRaises(display.EvidenceError, msg=payload):
                display.diagnose(self.csv_file, window_file=window)

    def test_invalid_timestamp_or_required_column_fails_closed(self) -> None:
        rows = sample_rows(3)
        rows[0]["TimeInDateTime"] = "unknown"
        self.write_rows(rows)
        with self.assertRaisesRegex(display.EvidenceError, "TimeInDateTime"):
            display.diagnose(self.csv_file)
        self.write_rows(sample_rows(3), fields=FIELDS[:-1])
        with self.assertRaisesRegex(display.EvidenceError, "missing columns"):
            display.diagnose(self.csv_file)

    def test_json_cli_is_offline_and_plan_does_not_execute_anything(self) -> None:
        self.write_rows(sample_rows(110))
        script = Path(display.__file__)
        plan = subprocess.run(
            [sys.executable, "-I", str(script), "--plan"],
            capture_output=True, text=True, check=True,
        )
        self.assertIn("NO CAPTURE STARTED", plan.stdout)
        target = Path(self.tmp.name) / "display.json"
        run = subprocess.run(
            [sys.executable, "-I", str(script), str(self.csv_file),
             "--foreground-confirmed", "--json", str(target)],
            capture_output=True, text=True, check=True,
        )
        self.assertIn("16.667 ms", run.stdout)
        saved = json.loads(target.read_text(encoding="utf-8"))
        self.assertEqual(saved["qualified_display_p99_ms"], 16.667)
        self.assertEqual(saved["selection"]["swapchain"], "0x123456")


if __name__ == "__main__":
    unittest.main()
