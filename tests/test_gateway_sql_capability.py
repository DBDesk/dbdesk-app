"""The transport is not the capability.

Wan: "kenapa tak berfungsi dekat mcp? sedangkan query yg dibuat tu adalah sql query jugak". He was right — a
connection that runs SQL through someone else's tool still runs SQL, and the connection already records which
dialect it speaks (`mcp_dialect` / `http_dialect`). The gates were keyed on the transport kind, so an MCP
PostgreSQL connection was refused the SQL builder, the SQL export and AI autocomplete.

Everything that only *builds SQL text* now asks `_sql_dialect(conn)`. Writes stay where they were: those need
a driver that can commit, which a read-only gateway is not.
"""

import asyncio
import json
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
BACKEND = ROOT / "backend"
sys.path.insert(0, str(BACKEND))

API_SOURCE = (BACKEND / "dbdesk_api.py").read_text(encoding="utf-8")

PG = {"id": "m1", "kind": "mcp", "mcp_dialect": "postgres", "dbname": "app", "readonly": True}
MY = {"id": "m2", "kind": "mcp", "mcp_dialect": "mysql", "dbname": "app", "readonly": True}
CH = {"id": "m3", "kind": "mcp", "mcp_dialect": "clickhouse", "dbname": "app", "readonly": True}
HTTP_PG = {"id": "h1", "kind": "http", "http_dialect": "postgres", "dbname": "app", "readonly": True}
MONGO = {"id": "m9", "kind": "mongodb", "readonly": True}

FILTERS = [
    {"column": "status", "op": "eq", "value": "active"},
    {"column": "created_at", "op": "gte", "value": "2026-01-01"},
    {"column": "note", "op": "contains", "value": "Ali"},
]


class DialectTest(unittest.TestCase):
    def setUp(self):
        import dbdesk_api as api

        self.api = api

    def test_a_gateway_reports_its_own_dialect(self):
        self.assertEqual(self.api._sql_dialect(PG), "postgres")
        self.assertEqual(self.api._sql_dialect(MY), "mysql")
        self.assertEqual(self.api._sql_dialect(CH), "clickhouse")
        self.assertEqual(self.api._sql_dialect(HTTP_PG), "postgres")

    def test_a_non_sql_store_has_no_dialect(self):
        self.assertEqual(self.api._sql_dialect(MONGO), "")

    def test_ai_autocomplete_accepts_a_sql_gateway(self):
        self.assertTrue(self.api._ai_kind_ok(PG))
        self.assertTrue(self.api._ai_kind_ok(HTTP_PG))
        self.assertFalse(self.api._ai_kind_ok(MONGO))


class TableSqlTest(unittest.TestCase):
    """The exact call the filter panel makes, through the real route function."""

    def setUp(self):
        self.home = tempfile.mkdtemp(prefix="dbdesk-sql-")
        import os

        os.environ["DBDESK_HOME"] = self.home
        data = Path(self.home) / "data"
        data.mkdir(parents=True, exist_ok=True)
        (data / "connections.json").write_text(
            json.dumps({"connections": [PG, MY, CH, MONGO]})
        )
        import dbdesk_api as api

        self.api = api

    def build(self, conn_id):
        return asyncio.run(
            self.api.table_sql(
                {
                    "connection_id": conn_id,
                    "database": "app",
                    "schema": "public",
                    "table": "send_accounts",
                    "filters": FILTERS,
                    "order_by": "created_at",
                    "order_dir": "desc",
                    "limit": 25,
                }
            )
        )["sql"]

    def test_postgres_gateway_gets_postgres_sql(self):
        sql = self.build("m1")
        self.assertIn('FROM "public"."send_accounts"', sql)
        self.assertIn("\"note\"::text ILIKE '%Ali%'", sql)
        self.assertIn('ORDER BY "created_at" DESC', sql)
        self.assertTrue(sql.rstrip().endswith("LIMIT 25;"))

    def test_mysql_gateway_gets_mysql_sql(self):
        sql = self.build("m2")
        self.assertIn("FROM `public`.`send_accounts`", sql)
        self.assertIn("LOWER(CAST(`note` AS CHAR)) LIKE LOWER('%Ali%')", sql)

    def test_clickhouse_gateway_gets_clickhouse_sql(self):
        sql = self.build("m3")
        self.assertIn("FROM `public`.`send_accounts`", sql)
        self.assertIn("positionCaseInsensitiveUTF8", sql)

    def test_a_store_with_no_sql_dialect_is_told_why(self):
        with self.assertRaises(Exception) as caught:
            self.build("m9")
        detail = getattr(caught.exception, "detail", str(caught.exception))
        self.assertIn("does not say which SQL dialect", detail)
        self.assertIn("MCP or HTTP gateway", detail)

    def test_the_gate_no_longer_mentions_the_transport(self):
        self.assertNotIn("SQL generation works on PostgreSQL, MySQL/MariaDB", API_SOURCE)
        self.assertIn("def _sql_dialect(conn: dict[str, Any]) -> str:", API_SOURCE)


class SqlExportTest(unittest.TestCase):
    def test_export_speaks_the_gateway_dialect(self):
        import dbdesk_api as api

        columns = [{"name": "id"}, {"name": "note"}]
        rows = [[1, "O'Brien"]]
        pg = api._sql_inserts(PG, "public", "t", columns, rows, dialect=api._sql_dialect(PG))
        my = api._sql_inserts(MY, "public", "t", columns, rows, dialect=api._sql_dialect(MY))
        self.assertIn('INSERT INTO "public"."t"', pg)
        self.assertIn("'O''Brien'", pg)
        self.assertIn("INSERT INTO `public`.`t`", my)
        self.assertIn("O\\'Brien", my)  # MySQL escapes the quote, PostgreSQL doubles it


if __name__ == "__main__":
    unittest.main()
