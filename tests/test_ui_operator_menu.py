"""The operator menu must match what a column can answer.

"contains" on an integer is not a filter, it is a syntax error waiting to happen: Postgres refuses
`id LIKE '%5%'` outright, MySQL accepts it and matches nothing, SQLite quietly compares text. The menu
is therefore built from the column's type — and this test runs the real function, extracted from the
bundle source, rather than restating its logic in Python.
"""

import json
import re
import shutil
import subprocess
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PLUGIN = (ROOT / "ui" / "src" / "plugin.js").read_text()

NODE = shutil.which("node")


def extract(name: str, until: str) -> str:
    start = PLUGIN.index(f"function {name}(")
    return PLUGIN[start : PLUGIN.index(until, start)]


FUNCTIONS = "\n".join(
    [
        extract("isEqualityType", "function filterOperatorOptions("),
        extract("filterOperatorOptions", "function shortenType("),
    ]
)


def menu_for(type_name: str) -> list[tuple[str, str]]:
    script = FUNCTIONS + f"\nconsole.log(JSON.stringify(filterOperatorOptions({json.dumps(type_name)})))"
    out = subprocess.run([str(NODE), "-e", script], capture_output=True, text=True, timeout=30)
    if out.returncode != 0:
        raise AssertionError(out.stderr[:400])
    return [(value, label) for value, label in json.loads(out.stdout)]


def operators_for(type_name: str) -> list[str]:
    script = FUNCTIONS + f"\nconsole.log(JSON.stringify(filterOperatorOptions({json.dumps(type_name)})))"
    out = subprocess.run([NODE, "-e", script], capture_output=True, text=True, timeout=30)
    if out.returncode != 0:
        raise AssertionError(out.stderr[:400])
    return [value for value, _label in json.loads(out.stdout)]


TEXT_OPS = ["contains", "contains_cs", "startswith", "startswith_cs", "endswith", "endswith_cs"]
COMPARE = ["eq", "neq", "gt", "lt", "gte", "lte", "in", "notin", "isnull", "notnull"]


@unittest.skipIf(NODE is None, "node is not installed")
class OperatorMenuTest(unittest.TestCase):
    def test_integers_are_not_offered_text_matching(self):
        for type_name in ("INTEGER", "int8", "bigint", "smallint"):
            self.assertEqual(operators_for(type_name), COMPARE, type_name)

    def test_numbers_dates_and_booleans_get_comparisons_only(self):
        for type_name in (
            "numeric(10,2)",
            "double precision",
            "real",
            "timestamp without time zone",
            "timestamptz",
            "date",
            "boolean",
            "money",
        ):
            self.assertEqual(operators_for(type_name), COMPARE, type_name)

    def test_text_columns_get_matching_and_comparisons(self):
        for type_name in ("TEXT", "varchar(255)", "character varying(80)", "nvarchar(50)", "citext", "uuid", "jsonb"):
            self.assertEqual(operators_for(type_name), TEXT_OPS + COMPARE, type_name)

    def test_an_unknown_type_keeps_every_operator(self):
        """Guessing "numeric" for a type we do not recognise would take choices away silently."""
        for type_name in ("", "geometry", "ARRAY", "user-defined"):
            self.assertEqual(operators_for(type_name), TEXT_OPS + COMPARE, type_name)

    def test_the_menu_names_the_case_behaviour(self):
        rendered = dict(menu_for("text"))
        self.assertEqual(rendered["contains"], "contains (ignores case)")
        self.assertEqual(rendered["contains_cs"], "contains (match case)")
        self.assertEqual(rendered["startswith"], "starts with (ignores case)")
        self.assertEqual(rendered["startswith_cs"], "starts with (match case)")
        self.assertEqual(rendered["endswith"], "ends with (ignores case)")
        self.assertEqual(rendered["endswith_cs"], "ends with (match case)")


class MenuIsBuiltFromTheColumnTest(unittest.TestCase):
    def test_the_renderer_asks_for_the_selected_columns_type(self):
        self.assertIn("children: filterOperatorOptions(", PLUGIN)
        self.assertIn("(columnsMeta.find(", PLUGIN)
        self.assertIn("(item) => item.name === filter.column", PLUGIN)

    def test_changing_the_column_drops_an_operator_it_cannot_answer(self):
        self.assertIn("const allowed = filterOperatorOptions(", PLUGIN)
        self.assertIn("if (!allowed.includes(op)) {", PLUGIN)


if __name__ == "__main__":
    unittest.main()
