"""Synthetic DxgKrnl history links must reject ambiguous process or token ownership."""

from pathlib import Path
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))
from etw_present_history import (  # noqa: E402
    DETAILED_START, HISTORY_START, HISTORY_STOP, PRESENT_INFO, QUEUE_START,
    EvidenceError, diagnose,
)


def event(kind: str, stamp: int, *, name: str = "renderer.exe", pid: int = 42,
          tid: int = 7, **fields: str) -> str:
    payload = ", ".join(f'"{key} : {value}"' for key, value in fields.items())
    return f"{kind}, {stamp}, {name} ({pid}), {tid}, 0, , , , , {payload}\n"


def history(stamp: int, *, token: str = "0xAA", data: str = "101",
            window: str = "0x10", name: str = "renderer.exe", pid: int = 42,
            width: int = 1280, stop_delta: int = 1500) -> str:
    source = event(DETAILED_START, stamp, name=name, pid=pid, Token=token,
                   Model="2", TokenData=data, Flags="0x80", CustomDuration="0",
                   VmBusChannel="0x0", DestWidth=str(width), DestHeight="720")
    queue = event(QUEUE_START, stamp + 7, name=name, pid=pid,
                  hContext="0x20", PacketType="7", SubmitSequence=str(stamp))
    present = event(PRESENT_INFO, stamp + 11, name=name, pid=pid, hWindow=window,
                    hContext="21", ReturnStatus="0", hSrcAllocHandle="0x31")
    stop = event(HISTORY_STOP, stamp + stop_delta, name="dwm.exe", pid=90,
                 tid=91, Token=token, Model="2", TokenData=data, Flags="0x80",
                 CustomDuration="0", VmBusChannel="0x0")
    return source + queue + present + stop


class EtwPresentHistoryTests(unittest.TestCase):
    def setUp(self) -> None:
        private = tempfile.TemporaryDirectory()
        self.addCleanup(private.cleanup)
        self.path = Path(private.name) / "dumper.txt"

    def write(self, contents: str) -> None:
        self.path.write_text("BeginHeader\n" +
                             f"{DETAILED_START}, TimeStamp, Process Name ( PID), ThreadID\n" +
                             "EndHeader\n" + contents, encoding="utf-8")

    def test_serially_reused_token_across_processes_is_paired_by_producer(self) -> None:
        other = history(5000, token="0xAA", data="202", window="0x11",
                        name="browser.exe", pid=99)
        self.write(history(1000) + other + history(8000))
        report = diagnose(self.path, pid=42, window="0x10")
        self.assertEqual(report["paired_history_events"], 2)
        self.assertEqual(report["other_process_pairs"], 1)
        self.assertEqual(report["window"], "0x10")
        self.assertEqual(report["software_history_to_dwm_stop_ms"]["p99_ms"], 1.5)
        self.assertIn("software", report["interpretation"])

    def test_boundary_orphan_and_other_process_tail_are_excluded(self) -> None:
        preceding = event(HISTORY_STOP, 50, name="dwm.exe", pid=90, tid=91,
                          Token="0xAA", Model="2", TokenData="101",
                          Flags="0x80", CustomDuration="0", VmBusChannel="0x0")
        uncompleted = event(HISTORY_START, 9000, name="browser.exe", pid=99,
                            Token="0xBB", Model="7", TokenData="0",
                            Flags="0x0", CustomDuration="0", VmBusChannel="0x0")
        self.write(preceding + history(1000) + uncompleted)
        report = diagnose(self.path, pid=42)
        self.assertEqual(report["boundary_orphan_stops_excluded"], 1)
        self.assertEqual(report["boundary_pending_other_processes_excluded"], 1)

    def test_overlap_same_token_fails_even_with_different_producer_pids(self) -> None:
        first = history(1000).splitlines(keepends=True)
        other = event(DETAILED_START, 1100, name="browser.exe", pid=99,
                      Token="0xAA", Model="2", TokenData="202", Flags="0x80",
                      CustomDuration="0", VmBusChannel="0x0", DestWidth="800", DestHeight="600")
        self.write("".join(first[:3]) + other + first[3])
        with self.assertRaisesRegex(EvidenceError, "overlapping"):
            diagnose(self.path, pid=42)

    def test_conflicting_history_payload_fails(self) -> None:
        self.write(history(1000).replace('"TokenData : 101"', '"TokenData : 202"', 1))
        with self.assertRaisesRegex(EvidenceError, "conflicting payload"):
            diagnose(self.path, pid=42)

    def test_wrong_surface_and_multiple_surfaces_fail(self) -> None:
        self.write(history(1000))
        with self.assertRaisesRegex(EvidenceError, "requested window"):
            diagnose(self.path, pid=42, window="0x99")
        self.write(history(1000) + history(5000, window="0x11"))
        with self.assertRaisesRegex(EvidenceError, "multiple target surfaces"):
            diagnose(self.path, pid=42)

    def test_missing_kernel_window_event_fails(self) -> None:
        self.write(history(1000).replace(PRESENT_INFO, "other-present-event"))
        with self.assertRaisesRegex(EvidenceError, "event counts differ"):
            diagnose(self.path, pid=42)

    def test_correlated_window_or_thread_mismatch_fails(self) -> None:
        self.write(history(1000).replace('"hWindow : 0x10"', '"hWindow : 0x0"'))
        with self.assertRaisesRegex(EvidenceError, "lacks a window"):
            diagnose(self.path, pid=42)
        lines = history(1000).splitlines(keepends=True)
        lines[1] = lines[1].replace("(42), 7,", "(42), 8,")
        self.write("".join(lines))
        with self.assertRaisesRegex(EvidenceError, "correlation is ambiguous"):
            diagnose(self.path, pid=42)

    def test_history_info_from_other_process_cannot_override_producer(self) -> None:
        # Kernel history Info can execute on an unrelated process's thread.
        spurious = event("Microsoft-Windows-DxgKrnl/PresentHistory/win:Info",
                         1050, name="renderer.exe", pid=42,
                         Token="0xAA", Model="0", TokenData="0")
        lines = history(1000).splitlines(keepends=True)
        self.write("".join(lines[:3]) + spurious + lines[3])
        report = diagnose(self.path, pid=42)
        self.assertEqual(report["paired_history_events"], 1)

    def test_pid_reuse_or_wrong_dwm_producer_fails(self) -> None:
        second = history(5000, name="other.exe")
        self.write(history(1000) + second)
        with self.assertRaisesRegex(EvidenceError, "PID reused"):
            diagnose(self.path, pid=42)
        self.write(history(1000).replace("dwm.exe (90)", "renderer.exe (42)"))
        with self.assertRaisesRegex(EvidenceError, "not owned by DWM"):
            diagnose(self.path, pid=42)

    def test_source_cannot_lurk_unfinished_or_without_queue_link(self) -> None:
        self.write(history(1000).rsplit(HISTORY_STOP, 1)[0])
        with self.assertRaisesRegex(EvidenceError, "no DWM history stop"):
            diagnose(self.path, pid=42)
        self.write(history(1000).replace(QUEUE_START, "other-queue-event"))
        with self.assertRaisesRegex(EvidenceError, "event counts differ"):
            diagnose(self.path, pid=42)


if __name__ == "__main__":
    unittest.main()
