"""Sample the exact owned Windows process until it exits; no working-set trimming.

The private commit charge and its peak are OS process counters. The system
commit charge and physical headroom are separate and are not added to them.
GPU segment accounting is emitted by the release RAM audit in the game log.
Where supported, EX2 reports private resident pages and shared commit separately.
"""

import csv
import ctypes as c
from ctypes import wintypes as w
import sys
import time


class Counters(c.Structure):
    _fields_ = [("cb", w.DWORD), ("faults", w.DWORD)] + [
        (name, c.c_size_t) for name in (
            "peak_ws", "ws", "peak_paged_pool", "paged_pool",
            "peak_nonpaged_pool", "nonpaged_pool", "commit", "peak_commit", "private",
        )
    ]


class CountersEx2(Counters):
    _fields_ = [("private_ws", c.c_size_t), ("shared_commit", c.c_uint64)]


def read_counters(get_info, handle):
    """Prefer EX2, but keep the extra fields unavailable on older systems."""
    for kind in (CountersEx2, Counters):
        pc = kind(cb=c.sizeof(kind))
        if kind is CountersEx2:
            # Some older implementations may accept a larger buffer without
            # actually filling the extension. Zero would be a false reading.
            pc.private_ws = c.c_size_t(-1).value
            pc.shared_commit = c.c_uint64(-1).value
        if get_info(handle, c.byref(pc), pc.cb):
            if kind is CountersEx2 and (
                pc.private_ws == c.c_size_t(-1).value or pc.shared_commit == c.c_uint64(-1).value
            ):
                continue
            return pc
    return None


class MemoryStatus(c.Structure):
    _fields_ = [("length", w.DWORD), ("load", w.DWORD)] + [
        (name, c.c_uint64) for name in (
            "total_phys", "available_phys", "total_commit", "available_commit",
            "total_virtual", "available_virtual", "extended_virtual",
        )
    ]


def sample(pid: int, expected_ticks: int) -> None:
    k = c.WinDLL("kernel32", use_last_error=True)
    k.OpenProcess.argtypes = [w.DWORD, w.BOOL, w.DWORD]
    k.OpenProcess.restype = w.HANDLE
    k.CloseHandle.argtypes = [w.HANDLE]
    k.CloseHandle.restype = w.BOOL
    k.GetProcessTimes.argtypes = [w.HANDLE] + [c.POINTER(w.FILETIME)] * 4
    k.GetProcessTimes.restype = w.BOOL
    k.K32GetProcessMemoryInfo.argtypes = [w.HANDLE, c.c_void_p, w.DWORD]
    k.K32GetProcessMemoryInfo.restype = w.BOOL
    k.GlobalMemoryStatusEx.argtypes = [c.POINTER(MemoryStatus)]
    k.GlobalMemoryStatusEx.restype = w.BOOL
    k.WaitForSingleObject.argtypes = [w.HANDLE, w.DWORD]
    k.WaitForSingleObject.restype = w.DWORD
    # query, VM read, synchronize; no allocation or mutation rights.
    handle = k.OpenProcess(0x0400 | 0x0010 | 0x100000, False, pid)
    if not handle:
        raise c.WinError(c.get_last_error())
    try:
        stamps = [w.FILETIME() for _ in range(4)]
        if not k.GetProcessTimes(handle, *(c.byref(t) for t in stamps)):
            raise c.WinError(c.get_last_error())
        created = stamps[0]
        ticks = (created.dwHighDateTime << 32) + created.dwLowDateTime + 504911232000000000
        if ticks != expected_ticks:
            raise RuntimeError("process creation time differs from capture identity")
        writer = csv.writer(sys.stdout, lineterminator="\n")
        user = c.WinDLL("user32", use_last_error=True)
        user.GetForegroundWindow.restype = w.HWND
        user.GetWindowThreadProcessId.argtypes = [w.HWND, c.POINTER(w.DWORD)]
        user.GetWindowThreadProcessId.restype = w.DWORD
        writer.writerow(("unix_ns", "pid", "creation_ticks", "private_bytes", "process_commit_bytes",
                         "peak_process_commit_bytes", "working_set_bytes", "peak_working_set_bytes",
                         "physical_available_bytes", "system_commit_limit_bytes", "system_commit_available_bytes",
                         "private_working_set_bytes", "shared_commit_bytes", "foreground_pid"))
        while True:
            state = k.WaitForSingleObject(handle, 0)
            if state == 0:
                break
            if state != 258:  # WAIT_TIMEOUT: still running
                raise c.WinError(c.get_last_error())
            pc = read_counters(k.K32GetProcessMemoryInfo, handle)
            ms = MemoryStatus(length=c.sizeof(MemoryStatus))
            if pc is None:
                if k.WaitForSingleObject(handle, 0) == 0:
                    break
                raise c.WinError(c.get_last_error())
            system_ok = k.GlobalMemoryStatusEx(c.byref(ms))
            foreground = w.DWORD()
            user.GetWindowThreadProcessId(user.GetForegroundWindow(), c.byref(foreground))
            writer.writerow((time.time_ns(), pid, ticks, pc.private, pc.commit, pc.peak_commit,
                             pc.ws, pc.peak_ws, ms.available_phys if system_ok else "",
                             ms.total_commit if system_ok else "", ms.available_commit if system_ok else "",
                             getattr(pc, "private_ws", ""), getattr(pc, "shared_commit", ""), foreground.value))
            sys.stdout.flush()
            state = k.WaitForSingleObject(handle, 1000)
            if state == 0:
                break
            if state != 258:
                raise c.WinError(c.get_last_error())
    finally:
        k.CloseHandle(handle)


if __name__ == "__main__":
    sample(int(sys.argv[1]), int(sys.argv[2]))
