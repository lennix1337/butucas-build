"""Synthetic regressions for the release drop-reason and nested census."""

import unittest
from datetime import datetime, timezone

from drop_reasons_diagnose import analyze, parse_line, residual


BASE = 1796790000
FPS = "40.7 fps, 24.6 ms/frame (release), 5559 draws/frame, 10.0 dropped, 0 pipelines being made"
REASONS = ("VICTORY_DROP_REASONS per frame: disabled structure builder stage 6.0/frame, "
           "dispatch missing host pipeline 3.0/frame, dispatch could not bind 0.5/frame")
SUBSET = ("missing dispatch host states (subset of drop reasons): intentionally left out 1.0/frame, "
          "refused 0.5/frame, making 0.5/frame, queued 0.5/frame, made since lookup 0.4/frame")
NONE_REASON = "VICTORY_DROP_REASONS per frame: none"
NONE_SUBSET = "missing dispatch host states (subset of drop reasons): none"


def line(offset, message):
    stamp = datetime.fromtimestamp(BASE + offset, timezone.utc).isoformat().replace("+00:00", "Z")
    return f"{stamp}  INFO victory_gpu::frames: {message}"


def group(offset, fps=FPS, reason=REASONS, subset=SUBSET):
    rows = [line(offset, fps)]
    if reason is not None:
        rows.append(line(offset + .01, reason))
    if subset is not None:
        rows.append(line(offset + .02, subset))
    return rows


def fixture(*groups):
    return [line for rows in groups for line in rows]


class DropReasonTests(unittest.TestCase):
    def test_whole_periods_only_with_nested_policy_not_double_counted(self):
        rows = fixture(*(group(i * 5) for i in range(7)))
        report = analyze(rows, (BASE + .03, BASE + 25.01))
        # Group at 10 has prior-prior end 0.02 outside the window;
        # group at 25 has a subset line beyond the end.
        self.assertEqual(report["coverage"]["whole_release_reports"], 2)
        self.assertEqual(report["coverage"]["whole_reason_reports"], 2)
        self.assertEqual(report["coverage"]["whole_subset_reports"], 2)
        self.assertEqual(report["coverage"]["missing_host_label_report_coverage"], 1)
        self.assertEqual(report["reasons"]["mean_of_report_means"]["intentional_policy_labels_per_frame"], 6)
        self.assertEqual(report["missing_dispatch_subset"]["mean_of_report_means"]["intentional_left_out_subset_per_frame"], 1)
        self.assertEqual(report["reasons"]["residual_mean_of_report_means"]["signed_residual_per_frame"], .5)
        self.assertEqual(report["missing_dispatch_subset"]["residual_mean_of_report_means"]["signed_residual_per_frame"], .1)
        self.assertEqual(report["missing_dispatch_subset"]["mean_of_report_means"]["observed_transient_subset_per_frame"], 1.4)
        self.assertEqual(report["warm_queue_observations"]["zero_queue_reports"], 2)
        self.assertEqual(report["release_dropped_mean_of_report_means_per_frame"], 10)

    def test_historical_missing_subset_unknown_not_zero(self):
        report = analyze(fixture(*(group(i * 5, subset=None) for i in range(4))),
                         (BASE - 1, BASE + 20))
        self.assertEqual(report["coverage"]["whole_reason_reports"], 2)
        self.assertEqual(report["coverage"]["whole_subset_reports"], 0)
        self.assertEqual(report["coverage"]["subset_absent_reports"], 2)
        self.assertEqual(report["coverage"]["missing_host_label_report_coverage"], 0)
        self.assertIsNone(report["missing_dispatch_subset"])
        self.assertIsNone(report["periods"][0]["subset"])

    def test_subset_independent_anchors_and_missing_host_rate_coverage(self):
        rows = fixture(group(0, subset=None), group(5, subset=None),
                       group(10), group(15), group(20), group(25, subset=None))
        report = analyze(rows, (BASE - 1, BASE + 30))
        self.assertEqual(report["coverage"]["whole_reason_reports"], 4)
        self.assertEqual(report["coverage"]["subset_unanchored_reports"], 2)
        self.assertEqual(report["coverage"]["whole_subset_reports"], 1)
        self.assertEqual(report["coverage"]["missing_host_label_report_coverage"], .25)
        self.assertEqual(report["coverage"]["missing_host_rate_sum_with_subset_fraction"], .25)

    def test_missing_reasons_distinct_from_explicit_none(self):
        empty = FPS.replace("10.0 dropped", "0.0 dropped")
        rows = fixture(group(0, empty, NONE_REASON, NONE_SUBSET),
                       group(5, empty, NONE_REASON, NONE_SUBSET),
                       group(10, empty, NONE_REASON, NONE_SUBSET),
                       group(15, empty, None, None))
        report = analyze(rows, (BASE - 1, BASE + 20))
        self.assertEqual(report["coverage"]["whole_release_reports"], 2)
        self.assertEqual(report["coverage"]["reason_absent_reports"], 1)
        self.assertEqual(report["periods"][0]["reasons"]["emitted_labels"], [])
        self.assertEqual(report["periods"][0]["reasons"]["residual"]["classified_per_frame"], 0)
        self.assertIsNone(report["periods"][1]["reasons"])
        self.assertIsNone(report["coverage"]["missing_host_label_report_coverage"])

    def test_residual_signed_and_rounding_relaxed_mismatch_not_rejected(self):
        self.assertFalse(residual(10, {"a": 9})["outside_rounding_only_bound"])
        self.assertTrue(residual(10, {"a": 8})["outside_rounding_only_bound"])
        self.assertEqual(residual(10, {"a": 13})["classification_excess_per_frame"], .3)
        self.assertEqual(residual(10, {"a": 13})["classified_to_parent_rate_ratio"], 1.3)
        rows = fixture(group(0), group(5), group(10, FPS.replace("10.0 dropped", "8.0 dropped"),
                       REASONS, SUBSET.replace("queued 0.5", "queued 1.5")))
        report = analyze(rows, (BASE - 1, BASE + 15))
        self.assertEqual(report["reasons"]["reports_outside_rounding_only_bound"], 1)
        self.assertEqual(report["reasons"]["residual_mean_of_report_means"]["signed_residual_per_frame"], -1.5)
        self.assertEqual(report["missing_dispatch_subset"]["residual_mean_of_report_means"]["signed_residual_per_frame"], -.9)

    def test_queue_separate_and_rounded_zero_missing_label_covered(self):
        reason = "VICTORY_DROP_REASONS per frame: dispatch missing host pipeline 0.0/frame"
        rows = fixture(group(0), group(5), group(10, FPS.replace("0 pipelines", "3 pipelines"), reason, NONE_SUBSET),
                       group(15, FPS, reason, NONE_SUBSET))
        report = analyze(rows, (BASE - 1, BASE + 20))
        self.assertEqual(report["warm_queue_observations"]["nonzero_queue_reports"], 1)
        self.assertEqual(report["warm_queue_observations"]["max_pipelines_being_made"], 3)
        self.assertEqual(report["coverage"]["missing_host_label_reports"], 2)
        self.assertIsNone(report["coverage"]["missing_host_rate_sum_with_subset_fraction"])

    def test_malformed_duplicate_or_unknown_label_refused(self):
        for rows in ([line(0, REASONS.replace("6.0/frame", "-6.0/frame"))],
                     [line(0, REASONS.replace("disabled structure builder stage", "other policy"))],
                     [line(0, FPS.replace("10.0 dropped", "nan dropped"))],
                     [line(0, NONE_REASON + ", draw did not run 1.0/frame")],
                     [line(0, "VICTORY_DROP_REASONS per frame: draw did not run 1.0/frame, draw did not run 2.0/frame")],
                     [line(0, "VICTORY_DROP_REASONS per frame: draw did not run 1.0/frame, dispatch could not bind 2.0/frame")],
                     group(0) + [line(.03, REASONS)],
                     [line(5, FPS), line(0, FPS)],
                     [line(0, FPS), line(0, FPS)]):
            with self.subTest(rows=rows), self.assertRaises(ValueError):
                analyze(rows, (BASE - 1, BASE + 20))

    def test_unassociated_rows_not_joined_and_detail_ignored(self):
        rows = fixture(group(0), group(5), group(10, subset=None))
        rows += [line(10.5, SUBSET), line(11, "missing dispatch host pipeline detail (state observed after lookup)")]
        report = analyze(rows, (BASE - 1, BASE + 20))
        self.assertEqual(report["coverage"]["unassociated_lines"]["subset"], 1)
        self.assertEqual(report["coverage"]["whole_subset_reports"], 0)
        self.assertIsNone(parse_line(line(0, "missing dispatch host pipeline detail (state observed after lookup)")))
        self.assertEqual(parse_line("\x1b[32m" + line(0, FPS) + "\x1b[0m")[0], "fps")

    def test_no_whole_periods_or_uninstrumented_capture(self):
        self.assertEqual(analyze(group(0), (BASE - 10, BASE + 10))["status"], "NO_WHOLE_RELEASE_REPORTS")
        rows = fixture(*(group(i * 5, reason=None, subset=None) for i in range(3)))
        report = analyze(rows, (BASE - 1, BASE + 20))
        self.assertEqual(report["status"], "NO_WHOLE_REASON_REPORTS")
        self.assertEqual(report["coverage"]["reason_absent_reports"], 1)
        self.assertIsNone(report["reasons"])
        for window in ((BASE, BASE), (float("nan"), BASE)):
            with self.assertRaises(ValueError):
                analyze(rows, window)


if __name__ == "__main__":
    unittest.main()
