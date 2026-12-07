"""Synthetic QPC/flight joins only; no title data or device access."""

import unittest

from flight_qpc_join import calibration, join, qpc_at


def fixture(*, anchors=True):
    events = []
    if anchors:
        events += [
            {"ph": "i", "name": "gather: QPC/TSC anchor", "ts": 1_000_000,
             "args": {"qpc_tick": 100_000, "tsc_bracket_ticks": 50}},
            {"ph": "i", "name": "present: QPC/TSC anchor", "ts": 2_000_000,
             "args": {"qpc_tick": 200_000, "tsc_bracket_ticks": 50}},
        ]
    events += [
        {"ph": "X", "name": "dstorage submit: mutex wait", "tid": 17, "ts": 1_250_000, "dur": 10_000},
        {"ph": "X", "name": "dstorage submit: wake", "tid": 17, "ts": 1_750_000, "dur": 1_000},
        {"ph": "X", "name": "dstorage submit: mutex wait", "tid": 19, "ts": 1_500_000, "dur": 350_000},
    ]
    return {"traceEvents": events, "otherData": {"ticks_per_second": 2_500_000_000}}


class JoinTests(unittest.TestCase):
    def test_sparse_calibration_interpolates_only_inside_anchors(self):
        anchors = calibration(fixture())
        self.assertEqual(qpc_at(1_500_000, anchors), 150_000)
        self.assertIsNone(qpc_at(999_999, anchors))
        self.assertIsNone(qpc_at(2_000_001, anchors))

    def test_same_frame_samples_keep_thread_identity_and_crossings_out(self):
        frames = [(100_000, 1), (140_000, 2), (160_000, 3), (180_000, 4), (200_000, 5)]
        result = join(fixture(), frames)
        self.assertEqual(result["anchor_count"], 2)
        self.assertEqual(len(result["same_frame"]), 2)
        self.assertEqual({r["tid"] for r in result["same_frame"]}, {17})
        self.assertEqual(result["cross_frame_or_incomplete_count"], 1)

    def test_no_anchor_or_wide_bracket_fails_closed(self):
        with self.assertRaisesRegex(ValueError, "fewer than two"):
            calibration(fixture(anchors=False))
        trace = fixture()
        trace["traceEvents"][1]["args"]["tsc_bracket_ticks"] = 2_000_000
        with self.assertRaisesRegex(ValueError, "fewer than two"):
            calibration(trace)

    def test_sparse_gap_refuses_unjustified_interpolation(self):
        known = [(100_000, 500), (30_000_000, 600)]
        self.assertIsNone(qpc_at(20_000_000, known))


if __name__ == "__main__":
    unittest.main()
