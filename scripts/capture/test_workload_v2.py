import io
import unittest
from workload_v2 import parse

HEADER="V 2 7 10000000 90 524288 2097152 scope=title_selected_native_queue_engines helpers=omitted resources=unknown completion=normal_host_direct_or_async_link_fences binds=selected_native_only copies=selected_native_only indirect=metadata_only identity=1\n"
def group(seq,a,b,f,domain=0,n=2):
    # Repeated recording id is legal, and must not be deduplicated.
    l=f"L {seq} 99 {'a'*64} {'b'*64} 0 0 "+" ".join(["1"]+["0"]*53)+"\n"
    return f"G {seq} {a} {b} {f} {n} 0 {domain}\n"+l*n+f"E {seq} {n} 0 0\n"
def frames():
    return [dict(frame_index=i+1,qpc_start_tick=a,qpc_end_tick=b,qpc_frequency_hz=10000000,
                 coverage_complete=True,selection_method="qpc_utc_estimate")
            for i,(a,b) in enumerate([(100,200),(200,300)])]
def direct():
    return HEADER+group(1,110,150,1)+"D 1 151\nC 1 1 1 155 relay\nS 1 1 156\n"+group(2,210,250,2)+"S 1 2 251\nC 1 2 2 260 relay\n"+group(3,310,320,3)
def run(s, pid=7, r=None):
    return parse(io.StringIO(s),pid,frames() if r is None else r)
class Tests(unittest.TestCase):
    def test_direct_occurrences_and_c_before_s(self):
        x=run(direct())
        self.assertTrue(x["qualified"]); self.assertEqual(x["selected"]["lists"],4)
        self.assertEqual(x["selected_counts"]["draw"],4)
        self.assertEqual(x["completion_groups"],{"normal_direct":2})
    def test_async_mixed_and_direct_link(self):
        s=HEADER+group(1,110,130,1,1)+group(2,131,150,1,2)
        s+="R 1 3 1 151 152 0 0 153 154 1 151 152 0 0 153 154 0 0 0 155 156\nO 1 1 1 160 relay\n"
        s+=group(3,210,250,2,1)+"D 2 251\nX 4 252 2 async-host-fence-ambiguous\nK 2 2 253 254 1 152\nU 2 2 2 260\n"+group(5,310,320,3)
        x=run(s); self.assertEqual(x["completion_groups"],{"async_links":2,"direct_link":1})
        with self.assertRaises(ValueError): run(s.replace("O 1 1 1 160","O 1 1 0 160"))
        with self.assertRaises(ValueError): run(s.replace("K 2 2 253 254 1 152","K 2 2 251 254 1 152"))
    def test_gaps_and_cuts(self):
        s=direct()
        for bad in [s.replace("E 1 2 0 0","E 1 1 1 0"),s.replace("S 1 2 251\n",""),
                    s[:s.index("G 3")]+"X 3 310 3 rescue\n"+group(4,311,320,3),
                    s[:s.index("G 3")],s[:s.index("G 3")]+"CUT 2 4 290 295 3 group-capacity 0\n",
                    s[:s.index("G 3")]+"CUT 2 4 310 320 2 group-capacity 0\n",
                    s.replace("G 1 110 150","G 1 95 150"),
                    s.replace("C 1 2 2 260","C 1 2 1 260")]:
            with self.assertRaises(ValueError): run(bad)
        ok=s[:s.index("G 3")]+"CUT 2 4 310 320 3 group-capacity 0\n"
        self.assertTrue(run(ok)["qualified"])
    def test_no_world_and_mismatch(self):
        self.assertFalse(parse(io.StringIO(direct()))["qualified"])
        with self.assertRaises(ValueError): run(direct(),pid=8)
        r=frames();r[1]["qpc_start_tick"]=201
        with self.assertRaises(ValueError): run(direct(),r=r)
    def test_completion_after_window(self):
        s=direct().replace("C 1 2 2 260 relay","C 1 2 2 360 relay")
        self.assertTrue(run(s)["qualified"])
    def test_wait_interval_without_submissions_is_retained(self):
        s=HEADER+group(1,110,150,1)+"S 1 1 151\nC 1 1 1 155 relay\n"+group(2,310,320,2)
        x=run(s)
        self.assertTrue(x["qualified"])
        self.assertEqual(x["covered_intervals"],2)
        self.assertEqual(x["intervals_without_selected_groups"],1)
        self.assertEqual(x["selected"]["lists"],2)
if __name__=="__main__": unittest.main()
