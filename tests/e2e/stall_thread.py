"""Pause one Linux thread to simulate a stuck encoder.
The rest of the process must keep running so the supervisor can detect the stall.
"""
from __future__ import annotations

import ctypes
import os
import time
from pathlib import Path
from typing import Final

# Linux ptrace(2) request constants (from `<sys/ptrace.h>`).
PTRACE_DETACH: Final[int] = 17
PTRACE_SEIZE: Final[int] = 0x4206
PTRACE_INTERRUPT: Final[int] = 0x4207
# `__WALL` flag: `waitpid()` ignores non-leader threads without it.
WAIT_ANY_THREAD: Final[int] = 0x40000000


def _ptrace(request: int, thread: int) -> None:
    """Invokes libc `ptrace(request, thread, NULL, NULL)` and raises `OSError` on failure."""
    libc = ctypes.CDLL(None, use_errno=True)
    if libc.ptrace(ctypes.c_long(request), ctypes.c_long(thread), None, None) != 0:
        code = ctypes.get_errno()
        raise OSError(code, f"ptrace {request:#x} on thread {thread}: {os.strerror(code)}")


def threads(process: int, name: str) -> list[int]:
    """Returns Linux TIDs inside `process` whose `/proc/<pid>/task/<tid>/comm` equals `name`."""
    found = []
    for task in Path(f"/proc/{process}/task").iterdir():
        try:
            if (task / "comm").read_text().strip() == name:
                found.append(int(task.name))
        except FileNotFoundError:
            continue  # A sibling thread can end during enumeration.
    return found


def _dies_within(thread: int, seconds: float) -> bool:
    """A dead thread keeps its whole process around until its tracer has noticed."""
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        found, status = os.waitpid(thread, WAIT_ANY_THREAD | os.WNOHANG)
        if found and (os.WIFEXITED(status) or os.WIFSIGNALED(status)):
            return True
        time.sleep(min(0.01, max(0.0, deadline - time.monotonic())))
    return False


def stall(thread: int, seconds: float) -> None:
    """Wait for the pause to end or the thread to exit.
    This requires permission to trace the test process.
    """
    _ptrace(PTRACE_SEIZE, thread)
    try:
        _ptrace(PTRACE_INTERRUPT, thread)
        os.waitpid(thread, WAIT_ANY_THREAD)
        if _dies_within(thread, seconds):
            return
    except BaseException:
        _ptrace(PTRACE_DETACH, thread)
        raise
    _ptrace(PTRACE_DETACH, thread)
