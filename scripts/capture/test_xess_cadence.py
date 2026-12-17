import unittest

from xess_cadence import audit


def trace(frame, identifier, *, latency=True, sources=True, reset=False, status=True):
    prefix = "INFO victory_gpu::xess::correlation: "
    def flag(value):
        return str(value).lower()
    eligible = latency and sources
    lines = [prefix + f"present eligibility frame={frame} id={identifier} latency={flag(latency)} sources={flag(sources)} eligible={flag(eligible)}"]
    if eligible:
        lines.append(prefix + f"tag history frame={frame} id={identifier} ui=0 reset={flag(reset)} camera_reset=false")
    if status:
        lines.append(prefix + f"SDK present status id={identifier} code=0 result={3 if reset else 0} enabled={int(eligible)} frames={2 if eligible and not reset else 1} requested={flag(eligible)}")
    return lines


class CadenceTests(unittest.TestCase):
    def test_stable(self):
        receipt = audit(trace(10, 1) + trace(11, 2), 10, 11)
        self.assertTrue(receipt["all_generated"])
        self.assertEqual(receipt["verified_multiplier_lower_bound"], 2)

    def test_missing_input_and_reset_are_separate(self):
        receipt = audit(trace(10, 1) + trace(11, 2, sources=False) + trace(12, 3, reset=True) + trace(13, 4), 10, 13)
        self.assertEqual(receipt["reasons"], {"generated": 2, "sources missing": 1, "history reset": 1})
        self.assertEqual(receipt["worst_streak_frames"], [11, 12])
        self.assertEqual(receipt["verified_multiplier_lower_bound"], 1.5)

    def test_gaps_and_duplicate_records_fail_closed(self):
        first = trace(10, 1)
        receipt = audit(first + first + trace(12, 2, status=False), 10, 12)
        self.assertFalse(receipt["all_generated"])
        self.assertEqual(receipt["verified_generated"], 0)
        self.assertEqual(receipt["longest_missing_generation_streak"], 3)

    def test_reused_id_cannot_qualify(self):
        receipt = audit(trace(10, 1) + trace(11, 1, status=False), 10, 11)
        self.assertEqual(receipt["verified_generated"], 0)


if __name__ == "__main__":
    unittest.main()
