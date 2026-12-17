import ctypes as c
import unittest

from memory_series import Counters, CountersEx2, read_counters


class MemoryCountersTests(unittest.TestCase):
    def test_extended_counters(self):
        def query(handle, ptr, size):
            self.assertEqual(handle, 7)
            self.assertEqual(size, c.sizeof(CountersEx2))
            pc = c.cast(ptr, c.POINTER(CountersEx2)).contents
            self.assertEqual(pc.cb, size)
            pc.private = 300
            pc.private_ws = 100
            pc.shared_commit = 200
            return True

        pc = read_counters(query, 7)
        self.assertEqual((pc.private, pc.private_ws, pc.shared_commit), (300, 100, 200))

    def test_legacy_fallback_does_not_invent_fields(self):
        sizes = []

        def query(handle, ptr, size):
            sizes.append(size)
            if size == c.sizeof(CountersEx2):
                return False
            c.cast(ptr, c.POINTER(Counters)).contents.private = 300
            return True

        pc = read_counters(query, 7)
        self.assertEqual(sizes, [c.sizeof(CountersEx2), c.sizeof(Counters)])
        self.assertEqual(pc.private, 300)
        self.assertFalse(hasattr(pc, "private_ws"))
        self.assertFalse(hasattr(pc, "shared_commit"))

    def test_failed_query(self):
        self.assertIsNone(read_counters(lambda *_: False, 7))

    def test_accepted_but_unfilled_extension_is_unavailable(self):
        def query(handle, ptr, size):
            c.cast(ptr, c.POINTER(Counters)).contents.private = 300
            return True

        pc = read_counters(query, 7)
        self.assertIs(type(pc), Counters)
        self.assertEqual(pc.private, 300)


if __name__ == "__main__":
    unittest.main()
