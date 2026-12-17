import tempfile
import unittest
from pathlib import Path

from memory_ab import compare, load


class MemoryAbTests(unittest.TestCase):
    def setUp(self):
        self.folder = tempfile.TemporaryDirectory()
        self.addCleanup(self.folder.cleanup)
        self.path = Path(self.folder.name) / "memory.csv"

    def capture(self, rows):
        self.path.write_text("unix_ns,pid,creation_ticks,private_bytes,working_set_bytes,private_working_set_bytes\n" + rows)
        return load(self.path)

    def test_full_and_missing_coverage(self):
        a = self.capture("1,2,3,100,80,\n2,2,3,120,90,\n")
        b = self.capture("3,4,5,70,60,50\n4,4,5,80,70,60\n")
        result = compare(a, b)
        delta = result["delta_after_minus_before_bytes"]
        self.assertEqual(delta["private_bytes"]["median"], -35)
        self.assertIsNone(delta["private_working_set_bytes"])
        self.assertEqual(result["after"]["metrics"]["private_working_set_bytes"]["coverage"], 2)

    def test_partial_coverage_and_window(self):
        a = self.capture("1,2,3,100,80,70\n2,2,3,120,90,\n3,2,3,140,110,80\n")
        self.assertIsNone(compare(a, a)["delta_after_minus_before_bytes"]["private_working_set_bytes"])
        _, selected = load(self.path, 2, 3)
        self.assertEqual(len(selected), 1)
        self.assertEqual(selected[0][1]["private_bytes"], 120)

    def test_reject_identity_and_nonmonotonic_timestamp(self):
        for rows in ("1,2,3,100,80,\n2,2,4,100,80,\n", "2,2,3,100,80,\n1,2,3,100,80,\n"):
            with self.assertRaises(ValueError):
                self.capture(rows)

    def test_bad_counter_and_missing_required(self):
        for rows in ("1,2,3,-1,80,\n", "1,2,3,,80,\n", "1,2,3,100,80\n"):
            with self.assertRaises(ValueError):
                self.capture(rows)


if __name__ == "__main__":
    unittest.main()
