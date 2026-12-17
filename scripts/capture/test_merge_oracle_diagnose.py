"""Synthetic regressions for the actual 70474467 landing report format."""

import unittest
from datetime import datetime, timezone

from merge_oracle_diagnose import analyze, compare, invariant_errors, parse_oracle


BASE = 1796790000
ORACLE = ("landing merge oracle 1/64: samples=2 invalid=1 piece_bytes=128 "
          "eligible=96 excluded=32 changed_bytes=4 byte_runs=3 "
          "cell_payload_bytes=64 cell_runs=2 modeled_bytes=80 "
          "run_cells[1,2-4,5-16,17-64,65+]=[2, 0, 0, 0, 0] scan_ns=12000")
LANDING = ("landing per frame (VICTORY_LAND=1, 4 threads): which pieces to fetch "
           "0.67 ms, then the fetches (the relay's line); looking through copies "
           "in the PC's memory 0.42 ms beside them and 0.00 ms more; merging "
           "what was fetched 9.38 ms (33.73 ms on all threads, 113 jobs), "
           "merging the others 0.25 ms (0.33 on all threads)")
LANDED = ("landed per frame: 581 pieces, 575 with a new byte; of their 7235 "
          "pages of 4 KiB 5170 with a new byte (20.2 MB), 0.8 MB in blocks "
          "of 32 bytes with one, 0.39 MB put as dwords; 28 pieces through "
          "a view of ours (VICTORY_LAND_BESIDE=1), 553 through the title's; "
          "4482 pages not there; asked for twice in a landing 0.0 MB; held "
          "already by an earlier fetch 0 pieces 0.0 MB (VICTORY_LAND_SKIP=0)")
CENSUS = ("copy-back census per frame (VICTORY_LAND_CENSUS): 10 copies; "
          "14.80 MB fetched, 3.30 MB of it new bytes put into title memory, "
          "1.00 MB left on the card (lazy), 0.00 MB of them already left, "
          "faults that landed a piece 0.00 reads 0.00 writes")


def line(offset, message):
    stamp = datetime.fromtimestamp(BASE + offset, timezone.utc).isoformat().replace("+00:00", "Z")
    return f"{stamp}  INFO victory_gpu::land: {message}"


def group(offset, oracle=ORACLE, landing=LANDING, census=True):
    rows = []
    if oracle is not None:
        rows.append(line(offset, oracle))
    rows.extend([line(offset + .01, landing), line(offset + .02, LANDED)])
    if census:
        rows.append(line(offset + .03, CENSUS))
    return rows


def fixture(*groups):
    return [row for rows in groups for row in rows]


class OracleTests(unittest.TestCase):
    def test_whole_reporting_periods_no_sample_extrapolation(self):
        rows = fixture(*(group(i) for i in range(7)))
        report = analyze(rows, (BASE + .02, BASE + 5.02))
        # Groups 2,3,4 included; group 5's census straddles end.
        self.assertEqual(report["coverage"]["whole_groups"], 3)
        self.assertEqual(report["raw_sample_totals"]["samples"], 6)
        self.assertEqual(report["raw_sample_totals"]["piece_bytes"], 384)
        self.assertEqual(report["raw_sample_totals"]["changed_bytes"], 12)
        self.assertEqual(report["coverage"]["invalid_samples"], 3)
        self.assertIsNone(report["coverage"]["actual_candidate_sampling_fraction"])
        self.assertAlmostEqual(report["sample_ratios"]["mean_scan_us_per_valid_sample"], 6)
        self.assertAlmostEqual(report["sample_ratios"]["modeled_fraction_of_eligible"], 80 / 96)
        self.assertEqual(report["landing"]["reports"], 3)

    def test_previous_report_end_not_assumed_reset_timestamp(self):
        rows = fixture(*(group(i) for i in range(5)))
        report = analyze(rows, (BASE + 1.01, BASE + 4.1))
        # Prior-prior completion is 1.03 for group 3 and 2.03 for 4.
        self.assertEqual(report["coverage"]["whole_groups"], 2)
        self.assertGreaterEqual(report["retained_report_bounds_unix"][0][0], BASE + 1.01)
        self.assertEqual(analyze(group(0), (BASE - 10, BASE + 10))["status"], "NO_WHOLE_REPORTS")

    def test_failed_counter_invariants_quarantined_not_repaired(self):
        bad = ORACLE.replace("excluded=32", "excluded=31")
        rows = fixture(group(0), group(1), group(2, bad), group(3))
        report = analyze(rows, (BASE - 1, BASE + 5))
        self.assertEqual(report["coverage"]["invariant_failed_groups"], 1)
        self.assertEqual(report["raw_sample_totals"]["samples"], 2)
        self.assertIn("eligible + excluded != piece bytes", report["quarantined_oracle_reports"][0]["errors"])

    def test_invariant_bounds_and_valid_per_piece_raw_fallback(self):
        self.assertEqual(invariant_errors(parse_oracle(ORACLE)), [])
        for before, after in (("samples=2", "samples=0"),
                              ("piece_bytes=128", "piece_bytes=131073"),
                              ("byte_runs=3", "byte_runs=1"),
                              ("changed_bytes=4", "changed_bytes=1"),
                              ("modeled_bytes=80", "modeled_bytes=81"),
                              ("modeled_bytes=80", "modeled_bytes=63"),
                              ("[2, 0, 0, 0, 0]", "[1, 0, 0, 0, 0]"),
                              ("[2, 0, 0, 0, 0]", "[0, 0, 0, 0, 2]")):
            with self.subTest(after=after):
                self.assertTrue(invariant_errors(parse_oracle(ORACLE.replace(before, after))))
        # Sum of per-piece min values need not equal min of the totals.
        self.assertEqual(invariant_errors(parse_oracle(ORACLE.replace("modeled_bytes=80", "modeled_bytes=72"))), [])

    def test_missing_reports_and_control_comparison(self):
        rows = fixture(group(0), group(1), group(2, None), group(3))
        observed = analyze(rows, (BASE - 1, BASE + 5))
        self.assertEqual(observed["coverage"]["whole_groups_without_oracle"], 1)
        self.assertEqual(observed["coverage"]["valid_oracle_group_fraction"], .5)
        control = analyze(fixture(*(group(i, None, LANDING.replace("9.38 ms", "8.38 ms"), False)
                                    for i in range(4))), (BASE - 1, BASE + 5))
        self.assertIsNone(control["raw_sample_totals"])
        self.assertEqual(control["status"], "NO_VALID_ORACLE_REPORTS")
        difference = compare(observed, control)
        self.assertAlmostEqual(difference["landing"]["observed_minus_control"]["card_merge_ms"], 1)
        self.assertNotIn("census", difference)
        control["landing"]["settings"]["threads"] = [8]
        self.assertEqual(compare(observed, control)["landing"]["status"], "SETTINGS_DIFFER")

    def test_malformed_duplicate_and_nonmonotonic_refused(self):
        for rows in ([line(0, ORACLE.replace("samples=2", "samples=-2"))],
                     [line(0, ORACLE), line(.01, ORACLE)],
                     [line(1, ORACLE), line(0, ORACLE)]):
            with self.subTest(rows=rows), self.assertRaises(ValueError):
                analyze(rows, (BASE - 1, BASE + 10))

    def test_unmatched_secondary_not_paired_across_reporting_gap(self):
        rows = fixture(group(0, census=False), group(1, census=False), group(2, census=False))
        rows.append(line(2.5, CENSUS))
        report = analyze(rows, (BASE - 1, BASE + 5))
        self.assertEqual(report["coverage"]["unmatched_secondary_lines"], 1)
        self.assertIsNone(report["census"])

    def test_invalid_only_is_not_observed_valid_samples(self):
        invalid_only = ("landing merge oracle 1/64: samples=0 invalid=2 piece_bytes=0 "
                        "eligible=0 excluded=0 changed_bytes=0 byte_runs=0 "
                        "cell_payload_bytes=0 cell_runs=0 modeled_bytes=0 "
                        "run_cells[1,2-4,5-16,17-64,65+]=[0, 0, 0, 0, 0] scan_ns=0")
        report = analyze(fixture(group(0), group(1), group(2, invalid_only)),
                         (BASE - 1, BASE + 5))
        self.assertEqual(report["status"], "NO_VALID_SAMPLES")
        self.assertEqual(report["coverage"]["invalid_samples"], 2)
        self.assertEqual(report["coverage"]["valid_sample_fraction"], 0)
        self.assertIsNone(report["sample_ratios"]["changed_fraction_of_eligible"])


if __name__ == "__main__":
    unittest.main()
