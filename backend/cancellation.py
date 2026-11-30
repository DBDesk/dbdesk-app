"""Stopping a query the user no longer wants to wait for.

The first thing this file had to fix is not the cancel button: it is that a slow query used to block the
whole server. Every route is `async def` but the engine calls are blocking C code, so a filter without an
index froze the event loop — the window could not even ask "are you still there?", let alone stop. So:

  1. DB work runs in a worker thread (see `in_thread`), which keeps the loop free;
  2. each request carries a token, and the engine registers the one thing that can stop it —
     `sqlite3.Connection.interrupt()` for SQLite, `terminate()` for the `psql`/`mysql` clients;
  3. POST /cancel/{token} pulls that handle.

What this can honestly promise: SQLite and the subprocess engines stop promptly. For the pure-Python
drivers we close the socket, which ends the wait but may leave the statement running on the server until
it notices the client is gone. That is stated in the UI rather than papered over.
"""

from __future__ import annotations

import threading
from typing import Callable

_LOCK = threading.Lock()
_RUNNING: dict[str, list[tuple[str, Callable[[], None]]]] = {}


def start(token: str, kind: str, stop: Callable[[], None]) -> None:
    """Register how to stop this work. Called from the worker thread, so it must be thread-safe."""
    if not token:
        return
    with _LOCK:
        _RUNNING.setdefault(token, []).append((kind, stop))


def finish(token: str) -> None:
    if not token:
        return
    with _LOCK:
        _RUNNING.pop(token, None)


def cancel(token: str) -> dict:
    """Stop whatever is running under this token. Returns what was stopped, for the UI to report."""
    with _LOCK:
        handles = _RUNNING.pop(token, [])
    stopped = []
    for kind, stop in handles:
        try:
            stop()
            stopped.append(kind)
        except Exception as exc:  # a dead process is not an error worth failing the request over
            stopped.append(f"{kind}: {type(exc).__name__}")
    return {"ok": bool(stopped), "stopped": stopped}


def running() -> list[str]:
    with _LOCK:
        return list(_RUNNING)
