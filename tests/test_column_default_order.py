"""Columns must default to the table's own order — the catalogue's, not the driver's.

Wan: "susunan column ni, kena ikut susunan asal dekat db (utk default, provided user tak rearrange)".
Two things can get in the way, and both were real here: the row payload can hand columns back in whatever
order the driver or gateway felt like (a JSON object round-trip makes that alphabetical), and a metadata
query without an ordinal ordering is at the server's mercy. So the grid now defaults to the *column
metadata* order, and every metadata query has to state its position order.
"""

import os
import re
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
BACKEND = ROOT / "backend"
sys.path.insert(0, str(BACKEND))

API = (BACKEND / "dbdesk_api.py").read_text(encoding="utf-8")

# Every module that can answer "what columns does this table have".
COLUMN_MODULES = [
    BACKEND / "dbdesk_api.py",
    BACKEND / "duckdb_kind.py",
    BACKEND / "oracle_kind.py",
    BACKEND / "vertica_kind.py",
    BACKEND / "cassandra_kind.py",
    BACKEND / "rest_kinds.py",
    BACKEND / "cloud_kinds.py",
    BACKEND / "mcp_gateway.py",
]

ORDER_HINTS = ("ordinal_position", "ORDINAL_POSITION", "attnum", "table_info", "position", "POSITION", "ord")


def function_bodies(text, names):
    """Crude but honest: cut each def's body up to the next top-level def."""
    found = {}
    for name in names:
        match = re.search(rf"^def {re.escape(name)}\(", text, re.M)
        if not match:
            continue
        rest = text[match.end() :]
        stop = re.search(r"^(?:def |class |# ---)", rest, re.M)
        found[name] = rest[: stop.start()] if stop else rest
    return found


class MetadataOrderTest(unittest.TestCase):
    def test_every_column_query_states_its_position_order(self):
        """A metadata query with no ordinal ordering can come back alphabetical, or in any order."""
        offenders = []
        for path in COLUMN_MODULES:
            text = path.read_text(encoding="utf-8")
            names = re.findall(r"^def (\w*columns\w*)\(", text, re.M)
            for name, body in function_bodies(text, names).items():
                if "ORDER BY" not in body.upper():
                    continue
                upper = body.upper()
                if not any(hint.upper() in upper for hint in ORDER_HINTS):
                    offenders.append(f"{path.name}:{name}")
        self.assertEqual(offenders, [], "these order columns without an ordinal position: " + ", ".join(offenders))

    def test_no_column_query_orders_by_name(self):
        """Alphabetical is exactly what the user is complaining about."""
        offenders = []
        for path in COLUMN_MODULES:
            text = path.read_text(encoding="utf-8")
            names = re.findall(r"^def (\w*columns\w*)\(", text, re.M)
            for name, body in function_bodies(text, names).items():
                if re.search(r"ORDER\s+BY\s+[`\"]?(?:c\.)?(?:column_name|name)[`\"]?\b", body, re.I):
                    offenders.append(f"{path.name}:{name}")
        self.assertEqual(offenders, [])

    def test_postgres_metadata_uses_attribute_number(self):
        body = function_bodies(API, ["_pg_columns"])["_pg_columns"]
        self.assertIn("a.attnum", body)
        self.assertIn("ORDER BY x.ord", body)


class GridDefaultOrderTest(unittest.TestCase):
    """The UI half: with no user order, the metadata decides; with one, the user does."""

    PLUGIN = (ROOT / "ui" / "src" / "plugin.js").read_text(encoding="utf-8")

    def test_default_order_comes_from_column_metadata(self):
        at = self.PLUGIN.index("  const orderedColumns = (() => {")
        block = self.PLUGIN[at : at + 1800]
        self.assertIn("if (!columnsMeta.length) return withIndex", block)
        self.assertIn("const position = new Map(columnsMeta.map((column, index) => [column.name, index]))", block)
        self.assertIn("return [...withIndex].sort((a, b) => rankOf(a) - rankOf(b))", block)

    def test_user_order_still_wins(self):
        at = self.PLUGIN.index("  const orderedColumns = (() => {")
        block = self.PLUGIN[at : at + 1800]
        user = block.index("if (columnOrder.length) {")
        meta = block.index("if (!columnsMeta.length) return withIndex")
        self.assertLess(user, meta, "the saved order must be consulted before the default")

    def test_the_order_can_be_reset_to_the_table_order(self):
        self.assertIn("children: 'Reset column order'", self.PLUGIN)
        self.assertIn("setColumnOrder([])", self.PLUGIN)


class CellAlignmentTest(unittest.TestCase):
    """Reordering a header must not move values under the wrong header.

    The grid used to walk the *row* when drawing cells, so a reordered `columns` array paired each new
    header with somebody else's value. Columns now carry where their value lives in the row.
    """

    PLUGIN = (ROOT / "ui" / "src" / "plugin.js").read_text(encoding="utf-8")

    def test_each_column_carries_its_value_position(self):
        at = self.PLUGIN.index("  const orderedColumns = (() => {")
        block = self.PLUGIN[at : at + 1600]
        self.assertIn("const withIndex = columns.map((column, index) => ({", block)
        self.assertIn("valueIndex: index", block)

    def test_cells_are_drawn_by_walking_columns_not_the_row(self):
        at = self.PLUGIN.index("columns.map((col, ci) => {")
        block = self.PLUGIN[at : at + 900]
        self.assertIn("const value = row[col.valueIndex === undefined ? ci : col.valueIndex]", block)
        self.assertNotIn("row.map((value, ci) =>", self.PLUGIN)

    def test_a_missing_value_reads_as_null_not_undefined(self):
        at = self.PLUGIN.index("columns.map((col, ci) => {")
        block = self.PLUGIN[at : at + 900]
        self.assertIn("const isNull = value === null || value === undefined", block)


class TableOrderRuntimeTest(unittest.TestCase):
    """End to end on SQLite: a table declared in a non-alphabetical order comes back in that order."""

    def test_rows_and_metadata_agree_with_the_declared_order(self):
        home = tempfile.mkdtemp(prefix="dbdesk-cols-")
        os.environ["DBDESK_HOME"] = home
        import dbdesk_api as api

        path = Path(home) / "order.db"
        import sqlite3

        with sqlite3.connect(path) as db:
            db.execute("create table t (zulu integer, alpha integer, mike integer, beta integer)")
            db.execute("insert into t values (1, 2, 3, 4)")

        conn = {
            "id": "order-test",
            "kind": "sqlite",
            "name": "order",
            "dbname": str(path),
            "readonly": True,
        }
        rows = api._rows(conn, "main", "t", 5, 0, "", "ASC", [])
        meta = api._columns(conn, "main", "t")
        declared = ["zulu", "alpha", "mike", "beta"]
        self.assertEqual([column["name"] for column in rows["columns"]], declared)
        self.assertEqual([column["name"] for column in meta], declared)
        self.assertNotEqual(declared, sorted(declared), "the fixture must not be alphabetical by accident")


if __name__ == "__main__":
    unittest.main()
