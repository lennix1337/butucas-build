"""Offline-only synthetic regressions for the real flight coverage analyzer."""

from __future__ import annotations

import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))
import flight_coverage_diagnose as coverage


def named(tid: int, name: str) -> dict:
    return {"ph": "M", "name": "thread_name", "pid": 1,
            "tid": tid, "args": {"name": name}}


def span(tid: int, ts: float, dur: float, name: str = "work") -> dict:
    return {"ph": "X", "name": name, "pid": 1, "tid": tid,
            "ts": ts, "dur": dur, "args": {"a": 0}}


def instant(tid: int, ts: float, name: str = "mark") -> dict:
    return {"ph": "i", "s": "t", "name": name, "pid": 1,
            "tid": tid, "ts": ts}


def trace(events: list[dict], dumped_at_us: float = 30_000_000.0) -> dict:
    return {"traceEvents": events, "otherData": {"dumped_at_us": dumped_at_us}}


class FlightCoverageTests(unittest.TestCase):
    def test_x_plus_instant_exact_capacity_is_censored_regardless_of_extent(self) -> None:
        events = [named(17, "victory-submit")]
        events.extend(span(17, 24_000_000 + i * 1000, 250) for i in range(6))
        events.extend(instant(17, 24_006_000 + i * 1000) for i in range(2))
        result = coverage.analyze(trace(events), ring_capacity=8)
        row = result["threads"][0]
        self.assertEqual((row["x_count"], row["instant_count"], row["retained_event_count"]), (6, 2, 8))
        self.assertTrue(row["ring_capacity_hit"])
        self.assertEqual(row["status"], "censored")
        self.assertIn("capacity", row["reason"])
        self.assertEqual(row["first_event_ts_us"], 24_000_000)
        self.assertEqual(row["last_event_end_us"], 24_007_000)
        self.assertEqual(row["observed_span_us"], 7000)
        self.assertIn("Nonproduction", " ".join(result["warnings"]))
        self.assertNotIn("FULL", json.dumps(result))

    def test_short_quiet_thread_and_x_end_are_not_full_20_seconds(self) -> None:
        events = [named(22, "victory-relay"), span(22, 1_000_000, 300_000),
                  instant(22, 3_000_000), span(22, 4_500_000, 800_000)]
        result = coverage.analyze(trace(events))
        row = result["threads"][0]
        self.assertEqual(row["status"], "insufficient_to_claim_20s")
        self.assertFalse(row["ring_capacity_hit"])
        self.assertEqual(row["observed_span_us"], 4_300_000)
        self.assertEqual(row["last_event_end_to_dump_us"], 24_700_000)
        self.assertEqual(result["global_kept_seconds_source_constant"], 20.0)
        self.assertEqual(result["dumped_at_us"], 30_000_000)
        self.assertIn("not UTC or QPC", result["metadata_origin"])

    def test_span_at_least_20_seconds_does_not_claim_full_coverage(self) -> None:
        result = coverage.analyze(trace([named(1, "victory-submit"),
                                         span(1, 1_000_000, 1),
                                         instant(1, 21_000_001)]))
        row = result["threads"][0]
        self.assertEqual(row["observed_span_seconds"], 20.000001)
        self.assertEqual(row["status"], "observed_extent_at_least_20s_unverified")
        self.assertFalse(row["ring_capacity_hit"])
        self.assertIn("never infer full 20s", result["coverage_claim"])

    def test_ecl_labels_on_victory_send_are_cross_thread_not_api_wall(self) -> None:
        events = [named(5, "victory-send"), named(6, "victory-submit"),
                  span(5, 100, 6000, coverage.ECL_LABELS[0]),
                  span(5, 200, 2000, coverage.ECL_LABELS[1]),
                  span(5, 300, 4500, coverage.ECL_LABELS[0]),
                  span(6, 100, 5000, coverage.ECL_LABELS[0])]
        rows = {r["tid"]: r for r in coverage.analyze(trace(events))["threads"]}
        self.assertEqual(rows[5]["ecl_intervals"][coverage.ECL_LABELS[0]]["count"], 2)
        self.assertEqual(rows[5]["ecl_intervals"][coverage.ECL_LABELS[1]]["count"], 1)
        self.assertEqual(rows[5]["ecl_intervals"][coverage.ECL_LABELS[0]]["kind"], coverage.ECL_KIND)
        self.assertIn("NOT ExecuteCommandLists API self wall", coverage.ECL_NOTE)
        self.assertTrue(rows[5]["cross_thread_span_start_affects_extent"])
        self.assertFalse(rows[6]["cross_thread_span_start_affects_extent"])
        self.assertEqual(rows[6]["ecl_intervals"], {})

    def test_missing_or_empty_m_is_explicit_and_unlabelled_events_are_excluded(self) -> None:
        empty = coverage.analyze(trace([]))
        self.assertEqual(empty["status"], "NO_IDENTIFIED_CPU_EVENTS")
        self.assertEqual(empty["threads"], [])
        self.assertTrue(any("No thread_name M" in msg for msg in empty["warnings"]))

        no_m = coverage.analyze(trace([span(7, 100, 20), instant(7, 120)]))
        self.assertEqual(no_m["threads"], [])
        self.assertEqual(no_m["unidentified_timed_events_by_tid"], {7: 2})
        self.assertEqual(no_m["status"], "NO_IDENTIFIED_CPU_EVENTS")

        metadata_only = coverage.analyze(trace([named(7, "victory-list-0")]))
        self.assertEqual(metadata_only["threads"][0]["status"], "no_observed_events")
        self.assertIsNone(metadata_only["threads"][0]["observed_span_us"])

    def test_gpu_card_pseudo_rings_are_not_cpu_threads_or_ring_censorship(self) -> None:
        events = [named(44, "card: our submissions"),
                  named(45, "card: title compute-queue submissions"),
                  named(8, "victory-send")]
        events.extend(span(44, i * 100, 100, coverage.ECL_LABELS[0]) for i in range(8))
        events.extend(instant(45, i * 100) for i in range(8))
        events.append(span(8, 2_000_000, 10))
        result = coverage.analyze(trace(events), ring_capacity=8)
        self.assertEqual(result["excluded_gpu_pseudo_tids"], [44, 45])
        self.assertEqual([r["tid"] for r in result["threads"]], [8])
        self.assertEqual(result["threads"][0]["status"], "insufficient_to_claim_20s")
        self.assertEqual(result["threads"][0]["ecl_intervals"], {})

    def test_missing_dump_and_bad_data_do_not_create_fictitious_coverage(self) -> None:
        result = coverage.analyze({"traceEvents": [named(5, "victory-submit"), span(5, 1, 2)]})
        self.assertIsNone(result["dumped_at_us"])
        self.assertIsNone(result["threads"][0]["last_event_end_to_dump_us"])
        self.assertTrue(any("No dumped_at_us" in item for item in result["warnings"]))
        with self.assertRaisesRegex(ValueError, "traceEvents"):
            coverage.analyze({"traceEvents": None})
        with self.assertRaisesRegex(ValueError, "ring_capacity"):
            coverage.analyze(trace([]), ring_capacity=0)
        with self.assertRaisesRegex(ValueError, "conflicting"):
            coverage.analyze(trace([named(1, "victory-send"), named(1, "victory-submit")]))
        with self.assertRaisesRegex(ValueError, "event ts"):
            coverage.analyze(trace([named(1, "victory-send"), span(1, float("nan"), 10)]))
        with self.assertRaisesRegex(ValueError, "X duration"):
            coverage.analyze(trace([named(1, "victory-send"), span(1, 10, -3)]))

    def test_cli_json_and_text_are_stdout_only_using_real_analyze(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            folder = Path(tmp)
            source = folder / "flight.json"
            source.write_text(json.dumps(trace([
                named(1, "victory-submit"), named(2, "victory-send"),
                span(1, 1000, 100), instant(1, 1200),
                span(2, 1700, 2300, coverage.ECL_LABELS[1]),
            ])), encoding="utf-8")
            cli = Path(coverage.__file__).resolve()
            cmd = [sys.executable, "-B", str(cli), str(source), "--ring-capacity", "8"]
            output = subprocess.run([*cmd, "--json"], capture_output=True, text=True, check=True)
            self.assertEqual(output.stderr, "")
            result = json.loads(output.stdout)
            self.assertEqual(result["ring_capacity"], 8)
            self.assertEqual(result["threads"][0]["instant_count"], 1)
            self.assertEqual(result["threads"][1]["ecl_intervals"][coverage.ECL_LABELS[1]]["kind"], coverage.ECL_KIND)
            human = subprocess.run(cmd, capture_output=True, text=True, check=True)
            self.assertIn("NOT API wall time", human.stdout)
            self.assertIn("insufficient_to_claim_20s", human.stdout)
            self.assertEqual(sorted(file.name for file in folder.iterdir()), ["flight.json"])


if __name__ == "__main__":
    unittest.main()
