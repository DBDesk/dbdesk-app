"""A column's type is a fact about the table, not about the reply that happened to carry the rows.

Wan hovered a header and got "created_at · unknown type". The table was on an MCP connection: the row
payload from that gateway carries bare column names, while the column metadata (`information_schema`) has
the type all along. The header now falls back to the catalogue, and a gateway that *does* report types no
longer has them thrown away in transit.
"""

import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
BACKEND = ROOT / "backend"
sys.path.insert(0, str(BACKEND))

API = (BACKEND / "dbdesk_api.py").read_text(encoding="utf-8")
PLUGIN = (ROOT / "ui" / "src" / "plugin.js").read_text(encoding="utf-8")


class HeaderLabelTest(unittest.TestCase):
    def test_the_header_type_falls_back_to_the_column_metadata(self):
        at = PLUGIN.index("const withIndex = columns.map((column, index) => ({")
        block = PLUGIN[at : at + 400]
        self.assertIn("type: column.type || (metaByName.get(column.name) || {}).type || ''", block)
        self.assertIn("const metaByName = new Map(columnsMeta.map((column) => [column.name, column]))", PLUGIN)

    def test_the_tooltip_never_says_unknown(self):
        titles = [line.strip() for line in PLUGIN.splitlines() if "col.type ||" in line]
        self.assertTrue(titles, "the header must name the type")
        for line in titles:
            self.assertNotIn("unknown type", line)
            self.assertIn("type not reported", line)

    def test_the_tooltip_still_teaches_the_reorder_gesture(self):
        at = PLUGIN.index("'type not reported'")
        self.assertIn("drag to reorder, Alt+←/→ to move", PLUGIN[at - 300 : at + 300])


class McpPayloadTest(unittest.TestCase):
    """The gateway that does report types must not have them dropped on the floor."""

    def test_types_from_the_gateway_survive(self):
        import dbdesk_api as api

        columns, rows = api._mcp_table(
            {"columns": [{"name": "id", "type": "bigint"}, {"name": "created_at", "type": "timestamptz"}],
             "rows": [[1, "2026-09-26T04:10:51Z"]]}
        )
        self.assertEqual([column["name"] for column in columns], ["id", "created_at"])
        self.assertEqual([column.get("type") for column in columns], ["bigint", "timestamptz"])
        self.assertEqual(rows, [[1, "2026-09-26T04:10:51Z"]])

    def test_bare_names_still_work(self):
        import dbdesk_api as api

        columns, _ = api._mcp_table({"columns": ["id", "company_id"], "rows": [[1, 6690]]})
        self.assertEqual([column["name"] for column in columns], ["id", "company_id"])
        self.assertNotIn("type", columns[0])

    def test_the_metadata_query_asks_for_the_type(self):
        at = API.index("def _mcp_columns(")
        body = API[at : at + 1600]
        self.assertIn("c.data_type AS type", body)
        self.assertIn("c.column_type AS type", body)


if __name__ == "__main__":
    unittest.main()
