"""Synthetic, offline-only regression for the opt-in real gather flight format."""

import copy
import unittest

from gather_phase_diagnose import ANCHOR, PHASES, ROOT, TOTAL, analyze


def x(name, ts, dur, uid=0, tid=27):
    return {"name": name, "ph": "X", "pid": 1, "tid": tid, "ts": ts,
            "dur": dur, "args": {"a": uid}}


def clock(ts, tick=1_000_000, tid=27):
    return {"name": ANCHOR, "ph": "i", "s": "t", "pid": 1, "tid": tid,
            "ts": ts, "args": {"qpc_tick": tick, "tsc_bracket_ticks": 80}}


def trace(events):
    return {"traceEvents": events, "otherData": {"ticks_per_second": 4_700_000_000,
            "qpc_ticks_per_second": 10_000_000}}


class GatherPhaseTests(unittest.TestCase):
    def valid(self):
        return trace([
            x(ROOT, 99, 1100),
            x(TOTAL, 100, 1000, 77),
            clock(101),
            x(PHASES[0], 110, 40, 77),
            x(PHASES[1], 200, 300, 77),
            x(PHASES[2], 510, 100, 77),
            x(PHASES[8], 620, 70, 77),
        ])

    def test_exact_uid_thread_and_anchor_no_present_or_display_inference(self):
        result = analyze(self.valid())
        self.assertEqual(result["status"], "OBSERVED_OPT_IN_SUBPHASES")
        self.assertEqual((result["submissions"], result["parent_covered"], result["clock_anchored"]), (1, 1, 1))
        row = result["details"][0]
        self.assertEqual(row["submission_uid"], 77)
        self.assertAlmostEqual(row["parent_gather_ms"], 1.0)
        self.assertAlmostEqual(row["measured_phase_sum_ms"], 0.51)
        self.assertAlmostEqual(row["unattributed_parent_ms"], 0.49)
        self.assertEqual(row["clock"]["qpc_anchor_tick"], 1_000_000)
        self.assertEqual(row["clock"]["approximate_first_phase_qpc_tick"], 1_000_090)
        self.assertTrue(row["clock"]["not_a_present_or_display_timestamp"])
        self.assertNotIn("display_p95", result)

    def test_missing_phase_is_unknown_not_a_zero_measurement(self):
        result = analyze(self.valid())
        self.assertNotIn(PHASES[3], result["distribution"])
        self.assertNotIn(PHASES[3], result["details"][0]["phases_ms"])
        self.assertEqual(result["distribution"][PHASES[1]]["observed"], 1)
        self.assertAlmostEqual(result["distribution"][PHASES[1]]["p95_ms"], 0.3)

    def test_no_instrumented_trace_reports_no_evidence(self):
        result = analyze(trace([x(ROOT, 100, 2000), {"name": "present", "ph": "i", "ts": 1000}]))
        self.assertEqual(result["status"], "NO_OPT_IN_PHASE_SPANS")
        self.assertNotIn("distribution", result)

    def test_no_uid_total_cannot_falsely_pair_old_clock_anchor(self):
        raw = self.valid()
        raw["traceEvents"] = [e for e in raw["traceEvents"] if e["name"] != TOTAL]
        result = analyze(raw)
        self.assertEqual(result["parent_covered"], 0)
        self.assertEqual(result["clock_anchored"], 0)
        self.assertIsNone(result["details"][0]["parent_gather_ms"])

    def test_duplicate_phase_and_interleaved_phase_are_refused(self):
        raw = self.valid()
        raw["traceEvents"].append(x(PHASES[1], 700, 10, 77))
        with self.assertRaisesRegex(ValueError, "duplicate"):
            analyze(raw)
        raw = self.valid()
        raw["traceEvents"].append(x(PHASES[3], 250, 80, 77))
        with self.assertRaisesRegex(ValueError, "overlapping"):
            analyze(raw)

    def test_wrong_generation_of_submission_or_nonunique_clock_is_refused(self):
        raw = self.valid()
        raw["traceEvents"].append(x(PHASES[5], 800, 20, 77, tid=28))
        with self.assertRaisesRegex(ValueError, "different threads"):
            analyze(raw)
        raw = self.valid()
        raw["traceEvents"].append(clock(102, 1_000_010))
        with self.assertRaisesRegex(ValueError, "ambiguous clock"):
            analyze(raw)

    def test_unattributed_time_not_added_as_fps_savings(self):
        raw = self.valid()
        raw["traceEvents"].append(x(TOTAL, 1300, 20, 78))
        result = analyze(raw)
        self.assertEqual(result["tagged_total_without_retained_subphases"], 1)
        self.assertEqual(result["submissions"], 1)
        self.assertIn("No phase duration is a demonstrated removable FPS cost", result["limits"])

    def test_invalid_timestamps_metadata_and_out_of_parent_are_rejected(self):
        raw = self.valid()
        raw["otherData"]["qpc_ticks_per_second"] = 0
        with self.assertRaisesRegex(ValueError, "QPC"):
            analyze(raw)
        raw = self.valid()
        raw["traceEvents"][-1]["ts"] = 1150
        with self.assertRaisesRegex(ValueError, "beyond"):
            analyze(raw)


if __name__ == "__main__":
    unittest.main()
