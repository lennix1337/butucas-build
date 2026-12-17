import unittest

from player_frame_journal import parse


def log(message):
    return "2026-12-12T21:00:00Z INFO victory_gpu::frame_journal: " + message


def batch(first, last, start, ends, world="Some(true)"):
    return log(f"base interval batch (CPU present boundaries) first={first} last={last} "
               f"world_window={world} hz=1000000 qpc_start={start} qpc_ends={ends} fg_on=10 fg_shown=20")


def hitch(i, start, end):
    return log(f"base hitch (CPU present boundaries) interval={i} qpc_start=Some({start}) "
               f"qpc_end=Some({end}) hz=1000000 world_hint=true")


class JournalTests(unittest.TestCase):
    def test_exact_boundary_continuity_and_unfinished_hitch(self):
        rows, summary = parse([batch(1, 2, 100000, [150000, 200001]), hitch(2, 150000, 200001),
                               batch(3, 3, 200001, [216668]), hitch(4, 216668, 300000)])
        self.assertEqual([r["over_50ms"] for r in rows], [False, True, False])
        self.assertEqual(summary["world_qpc_over_50ms"], 1)
        self.assertEqual(summary["orphan_hitches"][0]["interval"], 4)
        self.assertTrue(summary["unmeasured_final_tail"])
        self.assertFalse(summary["gaps"] or summary["errors"] or summary["missing_hitch_receipts"])

    def test_missing_and_duplicate_ranges_fail_closed(self):
        _, summary = parse([batch(1, 1, 100, [50001]), batch(3, 3, 60000, [70000]),
                            batch(3, 3, 60000, [70000]), batch(4, 4, 71000, [80000])])
        self.assertEqual(summary["gaps"], [[2, 2]])
        self.assertEqual(len(summary["errors"]), 2)

    def test_incomplete_qpc_and_unknown_world_not_qualified(self):
        rows, summary = parse([log("base interval batch (QPC incomplete) first=1 last=2 "
                                   "world_window=Some(true) intervals_us=[50001, 16000] fg_on=0 fg_shown=0"),
                               batch(3, 3, 300000, [400000], "None"), hitch(3, 300000, 400000)])
        self.assertEqual(rows[0]["clock"], "us")
        self.assertTrue(rows[0]["over_50ms"])
        self.assertEqual(summary["world_qpc_intervals"], 0)
        self.assertFalse(summary["missing_hitch_receipts"])

    def test_invalid_length_and_exact_hitch_mismatch(self):
        _, summary = parse([batch(1, 2, 100, [60000]), batch(1, 1, 100, [60000]), hitch(1, 101, 60000)])
        self.assertEqual(len(summary["errors"]), 2)


if __name__ == "__main__":
    unittest.main()
