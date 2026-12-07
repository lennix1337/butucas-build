"""Offline ETW API timing requires paired DXGI calls and never claims display."""

from pathlib import Path
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))
from dxgi_etw_fallback import EvidenceError, diagnose


def present(start: int, *, chain: str = "0xBEEF", thread: int = 42, result: int = 0,
            application: str = "victory.exe") -> str:
    header = f"{application} (1234),      " + str(thread) + ",   2, , , , , "
    return (
        f'Microsoft-Windows-DXGI/Present/win:Start, {start}, {header}"pIDXGISwapChain : {chain}", "Flags : 0"\n'
        f'Microsoft-Windows-DXGI/Present/win:Stop, {start + 210}, {header}"Result : {result}"\n'
    )


class DxgiEtwFallbackTests(unittest.TestCase):
    def setUp(self) -> None:
        self.folder = tempfile.TemporaryDirectory()
        self.addCleanup(self.folder.cleanup)
        self.trace = Path(self.folder.name) / "xperf.txt"

    def test_valid_api_intervals_report_qpc_relative_time_not_display(self) -> None:
        self.trace.write_text(present(1_000_000) + present(1_020_000) + present(1_040_000))
        report = diagnose(self.trace, pid=1234)
        self.assertEqual(report["completed_present_calls"], 3)
        self.assertEqual(report["process_name"], "victory.exe")
        self.assertEqual(report["present_api_interval"]["p95_ms"], 20.0)
        self.assertEqual(report["present_api_call_duration"]["p95_ms"], 0.21)
        self.assertIsNone(report["qualified_display_p99_ms"])
        self.assertIn("UNMEASURED", report["display_status"])

    def test_unmatched_or_failed_calls_fail_closed(self) -> None:
        for contents in (present(1_000_000, result=-1),
                         present(1_000_000).splitlines(keepends=True)[0],
                         present(1_000_000).splitlines(keepends=True)[1]):
            self.trace.write_text(contents)
            with self.assertRaises(EvidenceError):
                diagnose(self.trace, pid=1234)

    def test_mixed_swapchains_need_explicit_selection(self) -> None:
        self.trace.write_text(present(1_000_000) + present(1_020_000, chain="0xFEED")
                              + present(1_040_000))
        with self.assertRaisesRegex(EvidenceError, "swap chains"):
            diagnose(self.trace, pid=1234)
        report = diagnose(self.trace, pid=1234, swapchain="0xBEEF")
        self.assertEqual(report["present_api_interval"]["count"], 1)

    def test_missing_process_or_non_monotonic_stamps_fail(self) -> None:
        self.trace.write_text(present(1_000_000))
        with self.assertRaisesRegex(EvidenceError, "no completed"):
            diagnose(self.trace, pid=99)
        self.trace.write_text(present(1_040_000) + present(1_020_000))
        with self.assertRaisesRegex(EvidenceError, "non-increasing"):
            diagnose(self.trace, pid=1234)

    def test_pid_reuse_must_not_merge_two_applications_api_presents(self) -> None:
        # ETW can outlive the first process and Windows may recycle its PID.
        # Even matching swapchain pointer values are not proof of identity.
        self.trace.write_text(
            present(1_000_000, application="victory.exe")
            + present(1_020_000, application="unrelated.exe")
        )
        with self.assertRaisesRegex(EvidenceError, "PID reused"):
            diagnose(self.trace, pid=1234, swapchain="0xBEEF")

    def test_process_name_is_case_insensitive_in_xperf(self) -> None:
        self.trace.write_text(
            present(1_000_000, application="VICTORY.EXE")
            + present(1_020_000, application="victory.exe")
        )
        self.assertEqual(diagnose(self.trace, pid=1234)["present_api_interval"]["count"], 1)


if __name__ == "__main__":
    unittest.main()
