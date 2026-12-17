"""Synthetic checks: never infer game settings from the saved panel or launch a game."""

import unittest

from preset_audit import NATIVE60_CORE, native60_core_status, read_process_switches


class PresetAuditTests(unittest.TestCase):
    def test_runtime_overrides_saved_panel_are_valid_when_core_matches(self):
        panel = {"VICTORY_DLSS_PRESET": "e", "VICTORY_LOD_SCALE": "0.75", "VICTORY_FRAMEGEN": "1"}
        applied = dict(NATIVE60_CORE)
        self.assertNotEqual(panel["VICTORY_DLSS_PRESET"], applied["VICTORY_DLSS_PRESET"])
        self.assertEqual(native60_core_status(applied), ("MATCH", []))

    def test_fg_enabled_invalidates_native60_even_if_everything_else_matches(self):
        applied = dict(NATIVE60_CORE, VICTORY_FRAMEGEN="1")
        status, issues = native60_core_status(applied)
        self.assertEqual(status, "MISMATCH")
        self.assertIn("VICTORY_FRAMEGEN", issues[0])

    def test_lod_decimal_spelling_is_not_a_preset_change(self):
        for lod in ("1", "1.0", "1.00"):
            self.assertEqual(native60_core_status(dict(NATIVE60_CORE, VICTORY_LOD_SCALE=lod)), ("MATCH", []))
        for lod in ("0.9999", "1.01", "nan", "inf", "1.0bad"):
            self.assertEqual(native60_core_status(dict(NATIVE60_CORE, VICTORY_LOD_SCALE=lod))[0], "MISMATCH")

    def test_missing_or_empty_log_cannot_certify_settings(self):
        self.assertEqual(native60_core_status({})[0], "UNVERIFIED")
        applied = dict(NATIVE60_CORE)
        del applied["VICTORY_DLSS_PRESET"]
        self.assertEqual(native60_core_status(applied)[0], "UNVERIFIED")
        applied["VICTORY_LOD_SCALE"] = "0.75"
        self.assertEqual(native60_core_status(applied)[0], "MISMATCH")

    def test_parse_only_the_actual_process_log_line(self):
        self.assertEqual(read_process_switches("VICTORY_DLSS_PRESET=m"), {})
        values = read_process_switches("switches in this process: VICTORY_DLSS_PRESET=m VICTORY_LOD_SCALE=1")
        self.assertEqual(values, {"VICTORY_DLSS_PRESET": "m", "VICTORY_LOD_SCALE": "1"})


if __name__ == "__main__":
    unittest.main()
