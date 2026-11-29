"""The CLI, driven the way a user drives it: argv in, exit code and bytes out.

No server and no network — a temporary DBDESK_HOME with one SQLite connection is enough to prove the
contract that matters: the same connections the window uses, the same read-only refusal, and output
that a shell or a script can consume.
"""

import io
import json
import os
import sqlite3
import sys
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "backend"))


def _make_db(path: Path) -> None:
    db = sqlite3.connect(path)
    db.executescript(
        """
        create table customers (id integer primary key, name text not null, email text);
        create view paying as select id, name from customers;
        insert into customers (id, name, email) values
          (1, 'Aisyah', 'aisyah@example.com'),
          (2, 'Bala', 'bala@example.com'),
          (3, 'Chen', null);
        """
    )
    db.commit()
    db.close()


class CliTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.home = tempfile.mkdtemp(prefix="dbdesk-cli-")
        cls.dbpath = Path(cls.home) / "demo.db"
        _make_db(cls.dbpath)
        cls.previous_home = os.environ.get("DBDESK_HOME")
        os.environ["DBDESK_HOME"] = cls.home
        import dbdesk_api as api
        import cli

        cls.api = api
        cls.cli = cli
        # one writable connection and one read-only, the pair the guard is about
        api.save_connection_sync = None  # guard against accidental use of a sync shim
        for name, readonly in (("Demo", False), ("Prod", True)):
            api._save(
                [
                    *[c for c in api._load() if c["name"] != name],
                    {
                        "id": f"id-{name.lower()}",
                        "kind": "sqlite",
                        "name": name,
                        "dbname": str(cls.dbpath),
                        "user": "sqlite",
                        "port": 0,
                        "readonly": readonly,
                        "production": False,
                    },
                ]
            )

    @classmethod
    def tearDownClass(cls):
        if cls.previous_home is None:
            os.environ.pop("DBDESK_HOME", None)
        else:
            os.environ["DBDESK_HOME"] = cls.previous_home

    def run_cli(self, *argv):
        out, err = io.StringIO(), io.StringIO()
        with redirect_stdout(out), redirect_stderr(err):
            try:
                code = self.cli.main(list(argv))
            except SystemExit as exc:
                code = int(exc.code or 0)
        return code, out.getvalue(), err.getvalue()

    # ------------------------------------------------------------------ listing

    def test_connections_lists_both_modes(self):
        code, out, _ = self.run_cli("connections")
        self.assertEqual(code, 0)
        self.assertIn("Demo", out)
        self.assertIn("Prod", out)
        self.assertIn("read-only", out)

    def test_connections_json_is_machine_readable(self):
        code, out, _ = self.run_cli("connections", "--json")
        self.assertEqual(code, 0)
        payload = json.loads(out)
        names = {row["name"]: row for row in payload}
        self.assertIn("Demo", names)
        self.assertFalse(names["Demo"]["read_only"])
        self.assertTrue(names["Prod"]["read_only"])

    def test_unknown_connection_is_a_usage_error(self):
        code, _, err = self.run_cli("tables", "nope")
        self.assertEqual(code, 2)
        self.assertIn("no connection called 'nope'", err)

    # ------------------------------------------------------------------ schema

    def test_tables_and_views(self):
        code, out, _ = self.run_cli("tables", "Demo")
        self.assertEqual(code, 0)
        self.assertIn("customers", out)
        self.assertIn("view", out)

    def test_columns_without_schema_uses_the_only_one(self):
        code, out, _ = self.run_cli("columns", "Demo", "customers")
        self.assertEqual(code, 0)
        self.assertIn("email", out)
        self.assertIn("TEXT", out)

    # ------------------------------------------------------------------ data

    def test_query_table_output(self):
        code, out, _ = self.run_cli("query", "Demo", "select name from customers order by id")
        self.assertEqual(code, 0)
        for name in ("Aisyah", "Bala", "Chen"):
            self.assertIn(name, out)

    def test_query_json_round_trips(self):
        code, out, _ = self.run_cli(
            "query", "Demo", "select count(*) as n from customers where id < 99",
            "--format", "json"
        )
        self.assertEqual(code, 0)
        payload = json.loads(out)
        self.assertEqual(payload["rows"][0][0], 3)
        self.assertEqual(payload["row_count"], 1)

    def test_a_null_prints_empty_not_the_word_none(self):
        code, out, _ = self.run_cli("rows", "Demo", "customers", "--format", "csv")
        self.assertEqual(code, 0)
        self.assertNotIn("None", out)

    def test_format_flag_works_before_and_after_the_subcommand(self):
        first = self.run_cli("--format", "csv", "rows", "Demo", "customers")
        second = self.run_cli("rows", "Demo", "customers", "--format", "csv")
        self.assertEqual(first[0], 0)
        self.assertEqual(second[0], 0)
        self.assertEqual(first[1], second[1])

    # ------------------------------------------------------------------ the guard

    def test_read_only_connection_refuses_a_write(self):
        code, out, err = self.run_cli("query", "Prod", "delete from customers")
        self.assertEqual(code, 1, "a refused write must exit non-zero")
        self.assertIn("read-only", err)
        self.assertEqual(out, "")

    def test_a_writable_connection_can_write(self):
        code, _, err = self.run_cli(
            "query", "Demo", "insert into customers (id, name) values (99, 'Zara')"
        )
        self.assertEqual(code, 0, err)
        code, out, _ = self.run_cli("query", "Demo", "select count(*) from customers", "--json")
        self.assertGreaterEqual(json.loads(out)["rows"][0][0], 4)

    # ------------------------------------------------------------------ export

    def test_export_writes_a_csv_file(self):
        target = Path(self.home) / "out.csv"
        code, _, err = self.run_cli(
            "export", "Demo", "--table", "customers", "--out", str(target)
        )
        self.assertEqual(code, 0, err)
        text = target.read_text()
        self.assertIn("name,email", text.replace("\r", ""))
        self.assertIn("Aisyah", text)


if __name__ == "__main__":
    unittest.main()
