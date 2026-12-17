import unittest

from rt60_pair import assessment


def arm(p95, over=0, **extra):
    return {
        "eligible_for_visual_review": True,
        "rt_builds_observed": True,
        "sha256": "a" * 64,
        "measure_seconds": 60,
        "native_goal": {
            "complete_qpc_intervals": True, "fg_counters_zero": True,
            "p95_ms": p95, "over_50_ms": over,
            "timing_pass": p95 <= 16.667 and over == 0,
        },
        **extra,
    }


REVIEW = {
    "preset": "Series X", "rt_backend": "host-dxr",
    "matched_effective_settings": True, "matched_workload": True,
    "camera_response_checked": True, "rt_consumption_checked": True, "visual_parity_checked": True,
}


class Rt60PairTests(unittest.TestCase):
    def test_target_at_edge_with_matched_native_work(self):
        result = assessment(arm(31, 8), arm(16.667), REVIEW)
        self.assertTrue(result["target_met"])
        self.assertAlmostEqual(result["p95_delta_ms"], -14.333)

    def test_single_hitch_or_regression_prevents_target(self):
        for control, candidate in [(arm(31), arm(15, 1)), (arm(15), arm(16))]:
            result = assessment(control, candidate, REVIEW)
            self.assertTrue(result["comparable"])
            self.assertFalse(result["target_met"])

    def test_changed_identity_or_missing_real_rt_prevents_comparison(self):
        for kw in [{"sha256": "b" * 64}, {"measure_seconds": 30}, {"rt_builds_observed": False},
                   {"eligible_for_visual_review": False}]:
            self.assertFalse(assessment(arm(30), arm(16, **kw), REVIEW)["comparable"])

    def test_flags_alone_do_not_prove_native_rt_or_image(self):
        candidate = arm(16)
        candidate["native_goal"]["fg_counters_zero"] = False
        self.assertFalse(assessment(arm(30), candidate, REVIEW)["comparable"])
        for field in ["matched_workload", "camera_response_checked", "rt_consumption_checked", "visual_parity_checked"]:
            self.assertFalse(assessment(arm(30), arm(16), {**REVIEW, field: 1})["comparable"])


if __name__ == "__main__":
    unittest.main()
