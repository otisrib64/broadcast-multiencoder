"""Hangs one thread of a running process, as an overloaded GPU hangs only the encoder. Linux only."""
from __future__ import annotations

import ctypes
import os
import time
from pathlib import Path
from typing import Final

PTRACE_DETACH: Final[int] = 17
PTRACE_SEIZE: Final[int] = 0x4206
PTRACE_INTERRUPT: Final[int] = 0x4207
# waitpid() ignores threads without it.
WAIT_ANY_THREAD: Final[int] = 0x40000000


def _ptrace(request: int, thread: int) -> None:
    libc = ctypes.CDLL(None, use_errno=True)
    if libc.ptrace(ctypes.c_long(request), ctypes.c_long(thread), None, None) != 0:
        code = ctypes.get_errno()
        raise OSError(code, f"ptrace {request:#x} on thread {thread}: {os.strerror(code)}")


def threads(process: int, name: str) -> list[int]:
    found = []
    for task in Path(f"/proc/{process}/task").iterdir():
        try:
            if (task / "comm").read_text().strip() == name:
                found.append(int(task.name))
        except FileNotFoundError:
            continue  # A sibling thread can end during enumeration.
    return found


def stall(thread: int, seconds: float) -> None:
    _ptrace(PTRACE_SEIZE, thread)
    try:
        _ptrace(PTRACE_INTERRUPT, thread)
        os.waitpid(thread, WAIT_ANY_THREAD)
        time.sleep(seconds)
    finally:
        _ptrace(PTRACE_DETACH, thread)
