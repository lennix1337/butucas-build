import unittest

from ladder_receipt import focus_evidence, native_goal_evidence, settled_goal_evidence


class FocusTests(unittest.TestCase):
    def test_only_owned_window_samples_qualify(self):
        rows = [{"unix_ns": str(t * 10**9), "pid": "123", "foreground_pid": "123"}
                for t in range(100, 130)]
        self.assertEqual(focus_evidence(rows, 123, 100, 130), (True, 30))
        self.assertEqual(focus_evidence(rows[:10], 123, 100, 130), (False, 10))
        rows[5]["foreground_pid"] = "456"
        self.assertEqual(focus_evidence(rows, 123, 100, 130), (False, 30))
        self.assertEqual(focus_evidence(rows, 456, 100, 130), (False, 30))


class NativeGoalTests(unittest.TestCase):
    def test_gate_rejects_rounded_partial_generated_and_hitch_results(self):
        summary = {"frame_statistics": {"count": 100, "p95_ms": 16.0, "over_50_ms": 0},
                   "frame_selection": {"qpc_utc_estimate": 100, "selected_window_bracket_edge_ambiguous": 0}}
        log = "FG-on base presents since start: 0; SDK-reported frames presented with FG since start: 0"
        self.assertFalse(settled_goal_evidence(summary, log)["timing_pass"])
        summary["qpc_interval_statistics"] = {"count": 100, "complete": True, "p95_ms": 16.667, "over_50_ms": 0}
        self.assertTrue(settled_goal_evidence(summary, log)["timing_pass"])
        self.assertFalse(native_goal_evidence(summary, log)["timing_pass"])
        self.assertFalse(settled_goal_evidence(summary, "")["timing_pass"])
        self.assertFalse(settled_goal_evidence(summary, log.replace("start: 0", "start: 1"))["timing_pass"])
        summary["qpc_interval_statistics"]["over_50_ms"] = 1
        self.assertFalse(settled_goal_evidence(summary, log)["timing_pass"])
        summary["qpc_interval_statistics"].update(over_50_ms=0, p95_ms=16.6671)
        self.assertFalse(settled_goal_evidence(summary, log)["timing_pass"])
        summary["qpc_interval_statistics"].update(p95_ms=16.0, complete=False)
        self.assertFalse(settled_goal_evidence(summary, log)["timing_pass"])

    def test_full_gate_rejects_freeze_outside_settle_and_missing_coverage(self):
        log = "FG-on base presents since start: 0; SDK-reported frames presented with FG since start: 0"
        qpc = {"count": 2000, "complete": True, "p95_ms": 16.0, "over_50_ms": 0,
               "start_unix_ns": 100 * 10**9, "inspection_boundary_unix_ns": 170 * 10**9}
        summary = {"gameplay_qpc": qpc}
        self.assertTrue(native_goal_evidence(summary, log)["timing_pass"])
        freeze = "\n1970-01-01T00:01:45Z WARN victory_gpu::freeze: freeze: the frame took 291 ms"
        self.assertFalse(native_goal_evidence(summary, log + freeze)["timing_pass"])
        qpc["over_50_ms"] = 1
        self.assertFalse(native_goal_evidence(summary, log)["timing_pass"])
        qpc.update(over_50_ms=0, complete=False)
        self.assertFalse(native_goal_evidence(summary, log)["timing_pass"])


if __name__ == "__main__":
    unittest.main()
