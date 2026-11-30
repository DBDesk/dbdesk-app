"""Stopping work in flight: the registry, and the one engine we can prove locally.

Two claims are tested here, and both matter:

  * the registry calls the right stop function exactly once and forgets it afterwards;
  * `sqlite3.Connection.interrupt()` really does stop a statement running in another thread — the
    mechanism the window's Stop button relies on, exercised against a real database rather than mocked.
"""

import sqlite3
import sys
import threading
import time
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "backend"))

import cancellation  # noqa: E402


class RegistryTest(unittest.TestCase):
    def tearDown(self):
        cancellation.finish("t-test")

    def test_cancel_calls_the_stop_function(self):
        calls = []
        cancellation.start("t-test", "sqlite", lambda: calls.append("stop"))
        result = cancellation.cancel("t-test")
        self.assertEqual(calls, ["stop"])
        self.assertTrue(result["ok"])
        self.assertEqual(result["stopped"], ["sqlite"])

    def test_cancel_clears_the_entry_so_it_cannot_fire_twice(self):
        calls = []
        cancellation.start("t-test", "sqlite", lambda: calls.append("stop"))
        cancellation.cancel("t-test")
        cancellation.cancel("t-test")
        self.assertEqual(len(calls), 1)

    def test_an_unknown_token_is_not_an_error(self):
        self.assertEqual(cancellation.cancel("nobody")["ok"], False)

    def test_finish_removes_without_stopping(self):
        calls = []
        cancellation.start("t-test", "sqlite", lambda: calls.append("stop"))
        cancellation.finish("t-test")
        cancellation.cancel("t-test")
        self.assertEqual(calls, [], "a finished query must not be 'stopped' after the fact")

    def test_a_failing_stop_is_reported_not_raised(self):
        def boom():
            raise RuntimeError("process already gone")

        cancellation.start("t-test", "psql", boom)
        result = cancellation.cancel("t-test")
        self.assertTrue(result["ok"])
        self.assertIn("psql", result["stopped"][0])


class SqliteInterruptTest(unittest.TestCase):
    """The same call the app makes, against a real file: interrupt() from another thread."""

    def test_interrupt_stops_a_running_statement(self):
        # the statement runs in another thread, so the connection must allow that; in the app the
        # connection is opened inside the worker, which is why only the test needs the flag
        db = sqlite3.connect(":memory:", check_same_thread=False)
        db.execute("create table t (x integer)")
        db.executemany("insert into t values (?)", [(i,) for i in range(1000)])
        db.commit()

        outcome = {}

        def long_query():
            try:
                db.execute(
                    "with recursive c(x) as (select 1 union all select x + 1 from c where x < 200000000)"
                    " select count(*) from c"
                ).fetchall()
                outcome["result"] = "finished"
            except sqlite3.Error as exc:
                outcome["result"] = str(exc)

        cancellation.start("t-test", "sqlite", db.interrupt)
        worker = threading.Thread(target=long_query)
        started = time.monotonic()
        worker.start()
        time.sleep(0.4)
        cancellation.cancel("t-test")
        worker.join(timeout=10)
        took = time.monotonic() - started

        self.assertFalse(worker.is_alive(), "the statement should have stopped")
        self.assertIn("interrupt", outcome.get("result", "").lower())
        self.assertLess(took, 5, "stopping should be prompt, not eventually")


if __name__ == "__main__":
    unittest.main()
