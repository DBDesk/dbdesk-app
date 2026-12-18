"""A jsonb cell must read as JSON — `String({})` is `[object Object]` and says nothing about the value."""
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def source(name: str) -> str:
    return (ROOT / "ui" / "src" / name).read_text()


class CellDisplayTest(unittest.TestCase):
    def test_the_grid_and_the_editor_go_through_cell_display(self) -> None:
        plugin = source("plugin.js")
        self.assertIn("function cellDisplay(value)", plugin)
        self.assertIn("cellDisplay(value)", plugin)
        self.assertIn("cellDisplay(editor.value)", plugin)

    def test_cell_display_stringifies_objects(self) -> None:
        plugin = source("plugin.js")
        body = plugin[plugin.index("function cellDisplay(value)"):]
        head = body[:400]
        self.assertIn("typeof value === 'object'", head)
        self.assertIn("JSON.stringify(value, null, 2)", head)

    def test_csv_export_does_not_print_object_object(self) -> None:
        plugin = source("plugin.js")
        body = plugin[plugin.index("function toCsv(columns, rows)"):]
        self.assertIn("typeof value === 'object' ? JSON.stringify(value)", body[:400])


if __name__ == "__main__":
    unittest.main()
