import unittest

from flight_overlap_diagnose import analyze, union


def fixture():
    events = [
        {"ph": "i", "name": "gather: QPC/TSC anchor", "ts": t,
         "args": {"qpc_tick": t, "tsc_bracket_ticks": 10}}
        for t in (1000, 11000, 21000, 31000)
    ]
    for tid, name in [(1, "submit"), (2, "relay")]:
        events.append({"ph": "M", "tid": tid, "name": "thread_name", "args": {"name": name}})
        events += [{"ph": "i", "tid": tid, "ts": t} for t in (1000, 31000)]
    events += [{"ph": "X", "tid": tid, "name": name, "ts": t, "dur": d}
               for tid, name, t, d in [(1, "refresh", 6000, 12000), (1, "refresh", 8000, 2000),
                                        (2, "merge", 9000, 6000), (2, "merge", 20000, 3000)]]
    trace = {"traceEvents": events, "otherData": {"ticks_per_second": 2500000000, "qpc_ticks_per_second": 1000000}}
    rows = [{"frame_index": i, "qpc_end_tick": t, "frame_ms": "10.0", "qpc_frequency_hz": "1000000",
             "selection_method": "qpc_utc_estimate", "window_bracket_edge_ambiguous": "False"}
            for i, t in enumerate((1000, 11000, 21000, 31000), 1)]
    return trace, rows, {"r": ("submit", "refresh"), "m": ("relay", "merge")}


class OverlapTests(unittest.TestCase):
    def test_union_merges_nested_and_adjacent(self):
        self.assertEqual(union([(3, 5), (1, 4), (2, 3), (5, 6), (8, 9), (10, 10)]), [(1, 6), (8, 9)])

    def test_cross_frame_spans_clipped_and_nested_not_doubled(self):
        result = analyze(*fixture())
        self.assertEqual(result["frames"], 3)
        a, b, c = result["samples"]
        self.assertEqual(a["phase_ms"], {"r": 5, "m": 2})
        self.assertEqual(a["overlap_ms"], {"r & m": 2})
        self.assertEqual(b["phase_ms"], {"r": 7, "m": 5})
        self.assertEqual(b["observed_union_ms"], 8)
        self.assertEqual(c["phase_ms"], {"r": 0, "m": 2})

    def test_missing_frame_and_ambiguous_rows_refused(self):
        t, rows, s = fixture()
        rows.pop(1)
        self.assertEqual(analyze(t, rows, s)["frames"], 1)
        rows[-1]["window_bracket_edge_ambiguous"] = "True"
        self.assertEqual(analyze(t, rows, s)["frames"], 0)

    def test_sparse_anchors_and_unknown_thread_refused(self):
        t, rows, s = fixture()
        self.assertEqual(analyze(t, rows, s, max_gap_us=5000)["frames"], 0)
        s["r"] = ("unknown", "refresh")
        with self.assertRaises(ValueError):
            analyze(t, rows, s)


if __name__ == "__main__":
    unittest.main()
