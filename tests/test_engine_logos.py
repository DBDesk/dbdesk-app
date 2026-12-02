"""Every engine the app can open must be recognisable, not a grey generic icon.

Two ways a database gets an identity in the connection list:

- `DB_LOGO_DATA` — the vendor's own mark, taken from simple-icons (real path data, never hand-drawn).
- `DB_MONOGRAM` — initials, for vendors that do not license a mark for redistribution (Oracle, Vertica,
  Redshift, Athena, DynamoDB, Greenplum) and for the non-database kinds (an MCP server, an HTTP gateway).

The test is deliberately about *coverage*, because the failure that prompted it was silent: 20 engines were
rendering the same generic Codicon database glyph and nothing complained.
"""

import json
import re
import unittest
from pathlib import Path

UI = Path(__file__).resolve().parent.parent / "ui" / "src" / "plugin.js"
BUNDLE = Path(__file__).resolve().parent.parent / "plugin" / "desktop" / "plugin.js"

# what `kind` can be, from the backend's connection handling and the UI's own pickers
ENGINE_KINDS = [
    "sqlite",
    "duckdb",
    "postgres",
    "mysql",
    "mariadb",
    "sqlserver",
    "clickhouse",
    "oracle",
    "vertica",
    "cassandra",
    "redshift",
    "greenplum",
    "cockroachdb",
    "singlestore",
    "snowflake",
    "bigquery",
    "athena",
    "dynamodb",
    "elasticsearch",
    "influxdb3",
    "libsql",
    "d1",
    "mongodb",
    "redis",
    "mcp",
    "http",
]


def load_table(name: str) -> dict:
    source = UI.read_text(encoding="utf-8")
    match = re.search(rf"const {name} = (\{{.*?\}})\n", source, re.S)
    if not match:
        raise AssertionError(f"{name} is not in ui/src/plugin.js any more")
    return json.loads(match.group(1))


class EngineLogoCoverage(unittest.TestCase):
    def setUp(self) -> None:
        self.logos = load_table("DB_LOGO_DATA")
        self.monograms = load_table("DB_MONOGRAM")

    def key_for(self, kind: str) -> str:
        """The same mapping DatabaseLogo uses: MariaDB is a flavour, Postgres is named postgresql."""
        return "mariadb" if kind == "mariadb" else ("postgresql" if kind == "postgres" else kind)

    def test_every_engine_has_a_mark(self) -> None:
        missing = [
            kind
            for kind in ENGINE_KINDS
            if self.key_for(kind) not in self.logos and self.key_for(kind) not in self.monograms
        ]
        self.assertEqual(missing, [], f"these engines would render the generic icon: {missing}")

    def test_a_logo_is_real_path_data_and_a_real_colour(self) -> None:
        for kind, logo in self.logos.items():
            with self.subTest(kind=kind):
                self.assertRegex(logo["hex"], r"^[0-9A-Fa-f]{6}$", "colour must be six hex digits")
                self.assertTrue(logo["path"], "a logo with no path draws nothing")
                self.assertRegex(logo["path"][0], r"[Mm]", "an SVG path starts with a moveto command")
                self.assertGreater(len(logo["path"]), 20, "a path shorter than this is not a mark")

    def test_distinct_engines_do_not_share_one_identity(self) -> None:
        paths = [logo["path"] for logo in self.logos.values()]
        self.assertEqual(len(paths), len(set(paths)), "two engines are drawing the same shape")

    def test_vendors_that_license_no_mark_get_initials_rather_than_a_lookalike(self) -> None:
        # these have no redistributable mark in simple-icons; drawing one by hand would be a wrong logo
        for kind in ("oracle", "vertica", "redshift", "athena", "dynamodb", "greenplum"):
            with self.subTest(kind=kind):
                self.assertNotIn(self.key_for(kind), self.logos)
                self.assertIn(self.key_for(kind), self.monograms)
                self.assertTrue(self.monograms[self.key_for(kind)].isupper())

    def test_the_bundle_the_app_loads_carries_them(self) -> None:
        if not BUNDLE.exists():  # a fresh checkout builds it; this is a guard, not a build step
            self.skipTest("plugin bundle not built in this checkout")
        text = BUNDLE.read_text(encoding="utf-8", errors="replace")
        self.assertIn("DB_MONOGRAM", text, "the built bundle predates the logo work: run scripts/build-plugin.py")
        for kind in ("duckdb", "snowflake", "cassandra", "bigquery", "libsql", "d1", "cockroachdb"):
            with self.subTest(kind=kind):
                self.assertIn(f'"{kind}"', text)


if __name__ == "__main__":
    unittest.main()
