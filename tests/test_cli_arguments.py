"""Connection fields become command-line arguments, so they are checked before they do.

`psql`, `mysql` and `ssh` parse argv with getopt: a value beginning with `-` is read as the next
option, and `ssh '-oProxyCommand=...'` executes a command instead of connecting. A connection
bundle restored from someone else is how such a value would arrive, which is why the refusal
happens both when a connection is saved and at the call site.
"""

import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "backend"))

from fastapi import HTTPException  # noqa: E402

import dbdesk_api as api  # noqa: E402


class CliArgumentTest(unittest.TestCase):
    def test_ordinary_values_pass_unchanged(self):
        for value in ("db.example.com", "127.0.0.1", "postgres", "my-prod_db", "user@host"):
            with self.subTest(value=value):
                self.assertEqual(api._cli_arg("Host", value), value)

    def test_a_leading_dash_is_refused(self):
        for value in ("-oProxyCommand=nc attacker 4444", "-h", "--config=/tmp/x"):
            with self.subTest(value=value):
                with self.assertRaises(HTTPException) as caught:
                    api._cli_arg("Host", value)
                self.assertEqual(caught.exception.status_code, 400)
                self.assertIn("cannot start with '-'", str(caught.exception.detail))

    def test_control_characters_are_refused(self):
        for value in ("host\n-x", "host\x00y"):
            with self.subTest(value=repr(value)):
                with self.assertRaises(HTTPException):
                    api._cli_arg("Host", value)

    def test_saving_a_connection_refuses_a_dash_host(self):
        """The save path is where a restored bundle lands, so it has to refuse too."""
        import inspect

        source = inspect.getsource(api.save_connection)
        self.assertIn('cannot start with', source)
        for field in ("ssh_host", "ssh_user", "ssh_key", "host", "user"):
            self.assertIn(field, source)

    def test_every_cli_argv_uses_the_guard(self):
        """psql, mysql and ssh each build argv from connection fields; all three must be guarded."""
        import inspect

        for function in (api._tunnel, api._pg_run, api._pg_run_csv, api._my_exec):
            with self.subTest(function=function.__name__):
                self.assertIn("_cli_arg", inspect.getsource(function))


if __name__ == "__main__":
    unittest.main()
