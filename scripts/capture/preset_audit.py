"""Verify the native-60 core settings from *runtime* evidence, not panel choices.

This is only a configuration gate. Neither this module nor the runtime switch
line verifies scene, texture quality, hardware scanout or successful DLSS work.
"""

import re


NATIVE60_CORE = {
    "VICTORY_CONSOLE": "series-x",
    "VICTORY_NATIVE_1440P": "1",
    "VICTORY_DLSS": "1",
    "VICTORY_DLSS_MODE": "performance",
    "VICTORY_DLSS_PRESET": "m",
    "VICTORY_LOD_SCALE": "1",
    "VICTORY_FRAMEGEN": "0",
    "VICTORY_FRAME_GEN": "0",
}


def read_process_switches(line: str) -> dict[str, str]:
    """Reject absent evidence rather than treating launcher defaults as applied."""
    if not line.startswith("switches in this process: "):
        return {}
    return dict(re.findall(r"\b(VICTORY_[A-Z0-9_]+)=([^\s]+)", line))


def native60_core_status(applied: dict[str, str]) -> tuple[str, list[str]]:
    """Return MATCH, MISMATCH or UNVERIFIED with explicit field diagnostics."""
    if not applied:
        return "UNVERIFIED", ["missing process-side effective runtime settings"]
    def matches(key: str, actual: str, expected: str) -> bool:
        # The launcher can spell the same LOD scale as 1, 1.0 or 1.00.
        # Do not accept approximations, non-finite values, or missing fields.
        if key == "VICTORY_LOD_SCALE" and expected == "1":
            return re.fullmatch(r"1(?:\.0+)?", actual) is not None
        return actual == expected
    missing = [key for key in NATIVE60_CORE if key not in applied or applied[key] == "-"]
    wrong = [f"{key}: got {applied[key]!r}, expected {value!r}"
             for key, value in NATIVE60_CORE.items()
             if key in applied and applied[key] != "-" and not matches(key, applied[key], value)]
    if wrong:
        return "MISMATCH", wrong + [f"{key}: absent from runtime log" for key in missing]
    if missing:
        return "UNVERIFIED", [f"{key}: absent from runtime log" for key in missing]
    return "MATCH", []
