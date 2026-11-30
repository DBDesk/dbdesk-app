"""The query timeout is a preference, and SQLite finally has one.

It used to be a module constant of 30 s: too long for someone watching a filter, too short for a report
on a warehouse, and — for SQLite — not enforced at all, because the module constant only reached the CLI
clients and the drivers that have their own statement timeout. These tests cover the reading and
clamping of the preference, and prove that a SQLite statement is actually stopped (and reported as a
timeout rather than a crash) when the limit passes.
"""

import json
import os
import sqlite3
import sys
import tempfile
import threading
import time
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "backend"))

import dbdesk_api as api  # noqa: E402


class PreferenceTest(unittest.TestCase):
    def setUp(self):
        self.home = tempfile.mkdtemp(prefix="dbdesk-timeout-")
        self.previous = os.environ.get("DBDESK_HOME")
        os.environ["DBDESK_HOME"] = self.home

    def tearDown(self):
        if self.previous is None:
            os.environ.pop("DBDESK_HOME", None)
        else:
            os.environ["DBDESK_HOME"] = self.previous

    def write_prefs(self, value):
        # the app keeps prefs under <home>/data (see dbdesk_api._data_dir), not at the home root
        target = Path(self.home) / "data"
        target.mkdir(parents=True, exist_ok=True)
        (target / "prefs.json").write_text(json.dumps(value), encoding="utf-8")

    def test_no_prefs_file_means_the_default(self):
        self.assertEqual(api.query_timeout(), api.DEFAULT_QUERY_TIMEOUT)

    def test_no_file_missing_key_means_the_default(self):
        self.write_prefs({"notifications": True})
        self.assertEqual(api.query_timeout(), api.DEFAULT_QUERY_TIMEOUT)

    def test_a_sensible_value_is_used_as_given(self):
        self.write_prefs({"query_timeout": 90})
        self.assertEqual(api.query_timeout(), 90)

    def test_zero_means_no_limit_and_is_preserved(self):
        """0 must not be clamped up: "wait forever" is a real choice for a long report."""
        self.write_prefs({"query_timeout": 0})
        self.assertEqual(api.query_timeout(), 0)

    def test_absurd_values_are_clamped_not_honoured(self):
        self.write_prefs({"query_timeout": -5})
        self.assertEqual(api.query_timeout(), 0, "a negative limit reads as no limit")
        self.write_prefs({"query_timeout": 1})
        self.assertEqual(api.query_timeout(), api.MIN_QUERY_TIMEOUT)
        self.write_prefs({"query_timeout": 9999})
        self.assertEqual(api.query_timeout(), api.MAX_QUERY_TIMEOUT)

    def test_a_corrupt_prefs_file_does_not_break_queries(self):
        target = Path(self.home) / "data"
        target.mkdir(parents=True, exist_ok=True)
        (target / "prefs.json").write_text("{not json", encoding="utf-8")
        self.assertEqual(api.query_timeout(), api.DEFAULT_QUERY_TIMEOUT)

    def test_junk_in_the_field_does_not_break_queries(self):
        self.write_prefs({"query_timeout": "soon"})
        self.assertEqual(api.query_timeout(), api.DEFAULT_QUERY_TIMEOUT)


class SqliteTimeoutTest(unittest.TestCase):
    """The same progress-handler call the app makes, against a real database."""

    def setUp(self):
        self.home = tempfile.mkdtemp(prefix="dbdesk-timeout-run-")
        self.previous = os.environ.get("DBDESK_HOME")
        os.environ["DBDESK_HOME"] = self.home
        self.db = Path(self.home) / "t.db"
        con = sqlite3.connect(self.db)
        con.execute("create table t (x integer)")
        con.executemany("insert into t values (?)", [(i,) for i in range(500)])
        con.commit()
        con.close()
        self.conn = {"id": "probe", "kind": "sqlite", "name": "Probe", "dbname": str(self.db),
                     "user": "sqlite", "port": 0, "readonly": False}

    def tearDown(self):
        if self.previous is None:
            os.environ.pop("DBDESK_HOME", None)
        else:
            os.environ["DBDESK_HOME"] = self.previous

    def write_prefs(self, seconds):
        target = Path(self.home) / "data"
        target.mkdir(parents=True, exist_ok=True)
        (target / "prefs.json").write_text(json.dumps({"query_timeout": seconds}), encoding="utf-8")

    def test_a_long_statement_is_stopped_and_reported_as_a_timeout(self):
        self.write_prefs(api.MIN_QUERY_TIMEOUT)
        started = time.monotonic()
        with self.assertRaises(api.HTTPException) as caught:
            api._sqlite_query(
                self.conn,
                "with recursive c(x) as (select 1 union all select x + 1 from c where x < 400000000)"
                " select count(*) from c",
                10,
                True,
            )
        took = time.monotonic() - started
        self.assertEqual(caught.exception.status_code, 408)
        self.assertIn("timed out", str(caught.exception.detail))
        self.assertLess(took, api.MIN_QUERY_TIMEOUT + 6, "the limit should bite close to its deadline")

    def test_zero_runs_to_completion(self):
        self.write_prefs(0)
        result = api._sqlite_query(self.conn, "select count(*) as n from t", 10, True)
        self.assertEqual(result["rows"][0][0], 500)

    def test_a_quick_statement_is_untouched_by_the_handler(self):
        self.write_prefs(api.MIN_QUERY_TIMEOUT)
        result = api._sqlite_query(self.conn, "select max(x) as m from t", 10, True)
        self.assertEqual(result["rows"][0][0], 499)

    def test_the_page_size_is_not_confused_with_the_time_limit(self):
        """`limit` is the row cap; borrowing the name for the timeout silently broke paging."""
        self.write_prefs(60)
        result = api._sqlite_rows(self.conn, "main", "t", 3, 0, "", "ASC", [], "")
        self.assertEqual(len(result["rows"]), 3)
        self.assertTrue(result["truncated"])


if __name__ == "__main__":
    unittest.main()
