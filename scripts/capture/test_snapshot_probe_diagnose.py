"""Synthetic coverage of the coherent snapshot transport probe log."""

import unittest
from datetime import datetime, timezone

from snapshot_probe_diagnose import FIELDS, analyze, invariant_errors, parse_line


BASE = 1796790000
SAMPLE = dict(fetches=2, physical_bytes=16384, tiles=4, samples=2,
              sample_bytes=8192, vsr_packet_bytes=4120, vsp_packet_bytes=4192,
              vsr_packed=1, vsp_packed=1, unsupported_tiles=0, capped=0,
              invalid_fetches=1, scan_ns=12000)


def line(offset, counts=None):
    counts = SAMPLE if counts is None else counts
    stamp = datetime.fromtimestamp(BASE + offset, timezone.utc).isoformat().replace("+00:00", "Z")
    return (f"{stamp}  INFO victory_gpu::host::snapshot_probe: snapshot transport probe 1/64: "
            + " ".join(f"{k}={counts[k]}" for k in FIELDS))


def fixture(*offsets):
    return [line(t) for t in offsets]


class SnapshotProbeTests(unittest.TestCase):
    def test_exact_whole_periods_and_raw_ratios(self):
        result = analyze(fixture(0, 1, 2, 3, 4, 5, 6), (BASE + .1, BASE + 5))
        # Reports 3..5: prior-prior must be inside, end exactly inclusive.
        self.assertEqual(result["coverage"]["whole_reports"], 3)
        self.assertEqual(result["raw_totals"]["physical_bytes"], 3 * 16384)
        self.assertEqual(result["raw_totals"]["sample_bytes"], 3 * 8192)
        self.assertEqual(result["coverage"]["sampled_tile_fraction"], .5)
        self.assertEqual(result["coverage"]["sampled_byte_fraction"], .5)
        self.assertAlmostEqual(result["coverage"]["invalid_fetch_fraction"], 1/3)
        self.assertEqual(result["sample_packet_ratios"]["vsp_packet_bytes_per_sample_byte"], 4192/8192)
        self.assertEqual(result["sample_packet_ratios"]["vsr_packet_bytes_per_sample_byte"], 4120/8192)
        self.assertEqual(result["hypothetical_control_metadata"]["all_observed_tiles_if_one_batch_per_valid_fetch_bytes"], 144)
        self.assertEqual(result["hypothetical_control_metadata"]["sample_only_if_one_batch_per_represented_fetch_bytes_range"], [72, 96])
        self.assertEqual(result["retained_report_bounds_unix"], [[BASE+1, BASE+3], [BASE+2, BASE+4], [BASE+3, BASE+5]])

    def test_unknown_initial_periods_and_silent_resets(self):
        self.assertEqual(analyze(fixture(0, 1), (BASE-100, BASE+100))["status"], "NO_WHOLE_REPORTS")
        self.assertEqual(analyze(fixture(0, 5, 15), (BASE+1, BASE+20))["status"], "NO_WHOLE_REPORTS")
        result = analyze(fixture(0, 5, 15), (BASE, BASE+20))
        self.assertEqual(result["coverage"]["whole_reports"], 1)
        self.assertEqual(result["retained_report_bounds_unix"], [[BASE, BASE+15]])

    def test_invalid_only_and_no_sample_are_distinct(self):
        invalid = dict.fromkeys(FIELDS, 0) | {"invalid_fetches": 3}
        result = analyze([line(i, invalid) for i in range(3)], (BASE, BASE+3))
        self.assertEqual(result["status"], "NO_VALID_FETCHES")
        self.assertEqual(result["coverage"]["invalid_fetch_fraction"], 1)
        self.assertIsNone(result["coverage"]["sampled_byte_fraction"])
        self.assertIsNone(result["hypothetical_control_metadata"])
        empty = dict.fromkeys(FIELDS, 0) | {"fetches": 1, "physical_bytes": 12, "tiles": 1, "scan_ns": 5}
        result = analyze([line(i, empty) for i in range(3)], (BASE, BASE+3))
        self.assertEqual(result["status"], "NO_SAMPLED_TILES")
        self.assertEqual(result["coverage"]["sampled_tile_fraction"], 0)
        self.assertIsNone(result["sample_packet_ratios"]["vsp_packet_bytes_per_sample_byte"])

    def test_unsupported_tail_padding_and_different_byte_fraction(self):
        c = dict.fromkeys(FIELDS, 0) | dict(fetches=1, physical_bytes=4097, tiles=2,
                samples=1, sample_bytes=1, vsr_packet_bytes=9, vsp_packet_bytes=36, unsupported_tiles=1)
        result = analyze([line(i, c) for i in range(3)], (BASE, BASE+3))
        self.assertEqual(result["coverage"]["sampled_tile_fraction"], .5)
        self.assertEqual(result["coverage"]["sampled_byte_fraction"], 1/4097)
        self.assertEqual(result["coverage"]["unsupported_fraction_of_sampled_tiles"], 1)
        self.assertEqual(result["sample_packet_ratios"]["vsp_packet_bytes_per_sample_byte"], 36)
        self.assertIsNone(result["sample_packet_ratios"]["vsp_packed_fraction_of_supported_samples"])

    def test_capped_tiles_not_counted_as_samples(self):
        c = dict.fromkeys(FIELDS, 0) | dict(fetches=1, physical_bytes=4096*300, tiles=300,
                samples=256, sample_bytes=4096*256, vsr_packet_bytes=4104*256,
                vsp_packet_bytes=4128*256, capped=4)
        result = analyze([line(i, c) for i in range(3)], (BASE, BASE+3))
        self.assertEqual(result["coverage"]["sampled_tile_fraction"], 256/300)
        self.assertEqual(result["coverage"]["selected_tile_fraction_including_caps"], 260/300)
        self.assertEqual(result["coverage"]["capped_fraction_of_selected_tiles"], 4/260)

    def test_invariants_refuse_corrupt_coherent_reports(self):
        self.assertEqual(invariant_errors(SAMPLE), [])
        for changes in (dict(fetches=5), dict(physical_bytes=16385), dict(samples=5),
                        dict(sample_bytes=8193), dict(sample_bytes=8191), dict(vsr_packet_bytes=8208),
                        dict(vsr_packet_bytes=4119), dict(vsp_packet_bytes=4193),
                        dict(vsp_packed=2, unsupported_tiles=1), dict(capped=1),
                        dict(vsr_packed=0), dict(vsp_packed=0)):
            with self.subTest(changes=changes):
                with self.assertRaises(ValueError):
                    analyze([line(0, SAMPLE | changes)], (BASE, BASE+3))
        with self.assertRaisesRegex(ValueError, "empty emitted report"):
            analyze([line(0, dict.fromkeys(FIELDS, 0))], (BASE, BASE+3))

    def test_malformed_and_nonmonotonic_fail_closed(self):
        for lines in ([line(0).replace("1/64", "1/32")],
                      [line(0).replace("samples=2", "samples=-2")],
                      [line(0, SAMPLE | {"scan_ns": 2**64})],
                      [line(0) + " junk"], [line(0), line(0)],
                      [line(2), line(1)]):
            with self.subTest(lines=lines), self.assertRaises(ValueError):
                analyze(lines, (BASE, BASE+3))
        self.assertEqual(parse_line("\x1b[32m" + line(0) + "\x1b[0m")[1], SAMPLE)
        self.assertIsNone(parse_line("irrelevant log"))
        self.assertEqual(analyze(["irrelevant log"], (BASE, BASE+3))["status"], "NO_WHOLE_REPORTS")

    def test_invalid_window(self):
        for window in ((BASE, BASE), (BASE+1, BASE), (float("nan"), BASE)):
            with self.subTest(window=window), self.assertRaises(ValueError):
                analyze(fixture(0, 1, 2), window)


if __name__ == "__main__":
    unittest.main()
