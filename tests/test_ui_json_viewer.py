"""A callback body is data, not prose: it deserves to be read as JSON.

Wan, on a `res_body` column: "untuk data mcm ni, x blh ke kalau display tu bagi mudah baca?" The stored
text is a JSON body whose quotes were escaped by whatever wrote it — `{\\"Success\\":false,...}` — so the
viewer showed one long line of backslashes that wrapped mid-token.

The formatting lives in one function, `prettyJsonText`, and these tests execute it through node against the
source that ships, not against a copy of the idea.
"""

import json
import re
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PLUGIN = (ROOT / "ui" / "src" / "plugin.js").read_text(encoding="utf-8")


def function_source(name: str) -> str:
    start = PLUGIN.index(f"function {name}(")
    end = PLUGIN.index("\nfunction ", start + 10)
    return PLUGIN[start:end]


CASES = {
    # the shape Wan pasted: quotes escaped into the text itself
    "escaped": '{\\"Success\\":false,\\"Result\\":{\\"ErrorCode\\":\\"813\\"}}',
    # a JSON string holding JSON
    "double_encoded": json.dumps('{"a":1,"b":[1,2]}'),
    # already pretty-printed: nothing to add, so the viewer must not pretend it formatted anything
    "already_pretty": '{\n  "a": 1\n}',
    "plain_text": "813: Transaction in progress",
    "not_an_object": "[1,2,3]",
}


class PrettyJsonTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        harness = (
            function_source("prettyJsonText")
            + "\nexport { prettyJsonText };\n"
            + "const cases = "
            + json.dumps(CASES)
            + ";\n"
            + "const out = {};\n"
            + "for (const [k, v] of Object.entries(cases)) out[k] = prettyJsonText(v);\n"
            + "console.log(JSON.stringify(out));\n"
        )
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "probe.mjs"
            path.write_text(harness, encoding="utf-8")
            result = subprocess.run(
                ["node", str(path)], capture_output=True, text=True, timeout=60
            )
        if result.returncode != 0:
            raise AssertionError(f"node failed: {result.stderr[:400]}")
        cls.out = json.loads(result.stdout)

    def test_an_escaped_body_is_indented(self):
        formatted = self.out["escaped"]
        self.assertIsNotNone(formatted)
        lines = formatted.split("\n")
        self.assertEqual(lines[0], "{")
        self.assertIn('  "Success": false,', lines)
        self.assertIn('    "ErrorCode": "813"', formatted)
        self.assertNotIn('\\"', formatted, "the escapes are what made it unreadable")

    def test_a_double_encoded_body_is_unwrapped_once(self):
        formatted = self.out["double_encoded"]
        self.assertEqual(formatted.split("\n")[0], "{")
        self.assertIn('  "a": 1,', formatted)
        self.assertIn('"b": [', formatted)

    def test_already_pretty_text_is_left_alone(self):
        self.assertIsNone(self.out["already_pretty"])

    def test_prose_is_not_touched(self):
        self.assertIsNone(self.out["plain_text"])

    def test_an_array_body_is_formatted_too(self):
        self.assertIsNotNone(self.out["not_an_object"])
        self.assertTrue(self.out["not_an_object"].startswith("[\n  1,"))


class ViewerWiringTest(unittest.TestCase):
    """The viewer must offer the raw value, not only the readable one, and must not change what Copy gives."""

    def test_the_viewer_defaults_to_the_readable_form(self):
        at = PLUGIN.index("function CellEditor(")
        block = PLUGIN[at : at + 3500]
        self.assertIn("const pretty = useMemo(() => (readOnly ? prettyJsonText(value) : null)", block)
        self.assertIn("const [showFormatted, setShowFormatted] = useState(true)", block)
        self.assertIn("const shown = readOnly && showFormatted && pretty ? pretty : value", block)

    def test_raw_is_one_click_away(self):
        self.assertIn("children: 'Raw'", PLUGIN)
        self.assertIn("children: 'Formatted'", PLUGIN)
        self.assertIn("onClick: () => setShowFormatted(false)", PLUGIN)

    def test_copy_still_copies_what_is_stored(self):
        at = PLUGIN.index("const copySelection = async () => {")
        block = PLUGIN[at : at + 700]
        self.assertIn(": value", block, "with nothing selected, Copy must give the stored value")
        self.assertIn("children: 'Copy shown'", PLUGIN)

    def test_long_single_line_values_do_not_wrap_by_default(self):
        at = PLUGIN.index("const [wrapChoice, setWrapChoice] = useState(null)")
        block = PLUGIN[at : at + 600]
        self.assertIn("shown.length > 120 && !shown.includes('\\n')", block)

    def test_the_write_path_is_untouched(self):
        """Formatting a value the user is about to save would change the data behind their back."""
        at = PLUGIN.index("const pretty = useMemo(() => (readOnly ? prettyJsonText(value) : null)")
        self.assertIn("readOnly ?", PLUGIN[at : at + 90])


if __name__ == "__main__":
    unittest.main()
