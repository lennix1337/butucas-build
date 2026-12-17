import unittest

from ownership_diagnose import analyze

OB = "2026-12-09T01:00:00.000000Z INFO victory_loader::ownership_observer: "
LAND = "2026-12-09T01:00:00.000000Z INFO victory_gpu::land::census: "
MEM = "2026-12-09T01:00:00.000000Z INFO victory_gpu::memcensus: "
WALL = "2026-12-09T01:00:00.000000Z INFO victory_gpu::host: "


def arm():
    return OB + 'ownership observer armed: candidate events only, no coherence changes env="VICTORY_OWNERSHIP_OBSERVER"'


def event(kind, seq, obj, gen, extra=""):
    return OB + f'ownership candidate event="{kind}" seq={seq} object={obj} generation={gen} {extra}'


def create(seq, obj, gen, address=4096, size=64, replaced="None"):
    return event("create", seq, obj, gen, f"address={address} len={size} resource=22 bind=1 memory=2 replaced={replaced}")


def lock(seq, obj, gen, key=10, address=4096, size=64, mode="Some(1)", replaced="None"):
    return event("lock", seq, obj, gen, f"lock={key} address={address} len={size} raw_mode={mode} replaced={replaced}")


def header(n):
    return LAND + f"copy-back census per frame (VICTORY_LAND_CENSUS): {n} copies; 0.10 MB fetched"


def copy():
    return LAND + "  copy 0x1000+0x100 mapped, write-combined: fetched 0.120 MB, put 0.050 MB; changed pieces by what lazy did, MB: not private 0.050; touch faults 0.25 reads 0.10 writes, 0.25 cells landed for good"


class OwnershipTests(unittest.TestCase):
    def test_reused_generation_and_stale_unlock(self):
        result = analyze([arm(), create(1, 1, 1), lock(2, 1, 1),
                          event("release", 3, 1, 1, "open_locks=1"),
                          create(4, 1, 2), event("unlock", 5, 1, 1, "lock=10 current=false")])
        first, second = result["candidates"]
        self.assertIn("stale_lock_close", first["uncertainty"])
        self.assertIn("virtual_address_reused", second["uncertainty"])
        self.assertEqual(second["observed_locks"], 0)
        self.assertEqual(first["observed_lock_virtual_union_bytes"], 64)
        self.assertEqual(result["safe_gpu_only_count"], 0)

    def test_periodic_bytes_never_attributed_even_when_unique(self):
        result = analyze([arm(), create(1, 1, 1), header(0), header(1), copy()])
        row = result["correlations"][0]
        self.assertEqual(row["candidates"][0]["relation"], "observed_generation_spans_emission_window")
        self.assertEqual(row["candidates"][0]["overlap_logical_bytes"], 64)
        self.assertEqual(row["fetched_MB_per_frame"], .120)
        self.assertIsNone(row["attributable_transfer_bytes"])
        self.assertEqual(row["identity"], "unproven")
        self.assertIn("mapped_copy_possible_physical_alias", result["candidates"][0]["uncertainty"])

    def test_overlap_modes_and_missing_coverage(self):
        result = analyze([arm(), create(1, 1, 1), create(2, 2, 2, 4128),
                          lock(4, 1, 1, address=9000, mode="None"), header(20), copy()])
        self.assertTrue(result["observer"]["incomplete_stream"])
        self.assertEqual(result["observer"]["issues"]["observer_sequence_gap_or_reorder"], 1)
        self.assertEqual(result["observer"]["issues"]["land_census_unlisted_copies"], 19)
        self.assertEqual(len(result["correlations"][0]["candidates"]), 2)
        first = result["candidates"][0]
        self.assertEqual(first["raw_modes"], {"unknown": 1})
        self.assertIn("lock_range_outside_logical_interval_or_alias", first["uncertainty"])
        self.assertIn("overlapping_live_virtual_intervals", first["uncertainty"])

    def test_delayed_census_and_exact_small_readback(self):
        result = analyze([arm(), create(1, 1, 1), lock(2, 1, 1),
            MEM + "memory census, host copies of 64 MiB and more: 0x1000+64 MB two-sided: recorded CPU reads by [Map, Copy]",
            WALL + 'walls trace: shader-written card buffers merged into title memory in this frame frame=2 count=1 buffers=["0x1000+0x100: 2 pieces, 44 fetched, 12 written"]',
            WALL + "walls trace: a read-back lands in title memory frame=2 to=0x1004 bytes=8 values=[0.0, 0.0]"])
        mem, merged, readback = result["correlations"]
        self.assertEqual(mem["recorded_cpu_consumers"], ["Map", "Copy"])
        self.assertEqual(merged["written_bytes"], 12)
        self.assertEqual(merged["candidates"][0]["relation"], "time_scope_unknown")
        self.assertEqual(readback["candidates"][0]["overlap_logical_bytes"], 8)
        self.assertIsNone(readback["attributable_transfer_bytes"])
        self.assertEqual(result["candidates"][0]["unknown_access_mode_locks"], 1)

    def test_no_observer_and_stopped_observer_are_incomplete(self):
        self.assertTrue(analyze([header(1), copy()])["observer"]["incomplete_stream"])
        result = analyze([arm(), create(1, 1, 1), OB + "ownership observer stopped at its diagnostic limit; the event stream is incomplete"])
        self.assertTrue(result["observer"]["incomplete_stream"])
        self.assertFalse(result["observer"]["complete_access_coverage"])

    def test_partial_window_and_address_only(self):
        result = analyze([arm(), header(0), create(1, 1, 1), header(1), copy(),
                          event("release", 2, 1, 1), header(0), header(1), copy()])
        first, second = result["correlations"]
        self.assertEqual(first["candidates"][0]["relation"], "generation_partial_window")
        self.assertEqual(second["candidates"][0]["relation"], "historical_address_only")

    def test_mixed_runs_suppress_address_join(self):
        result = analyze([arm(), create(1, 1, 1), header(1), copy(), arm(), header(1), copy()])
        self.assertTrue(result["observer"]["mixed_runs_suspected"])
        self.assertTrue(result["observer"]["correlations_suppressed"])
        self.assertTrue(all(not row["candidates"] for row in result["correlations"]))

    def test_missing_process_header_cannot_certify_emission_window(self):
        rows = [arm(), create(1, 1, 1), header(0), header(1), copy()]
        result = analyze(rows)
        self.assertTrue(result["observer"]["incomplete_stream"])
        self.assertFalse(result["correlations"][0]["unique_interval_candidate_spans_emission_window"])
        result = analyze(["victory        123 bytes, BLAKE3 example"] + rows)
        self.assertFalse(result["observer"]["incomplete_stream"])
        self.assertTrue(result["correlations"][0]["unique_interval_candidate_spans_emission_window"])
        self.assertFalse(result["observer"]["complete_access_coverage"])
        self.assertEqual(result["safe_gpu_only_count"], 0)


if __name__ == "__main__":
    unittest.main()
