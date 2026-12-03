"""Text that looks crisp: no smoothing override, no kerning path, no half-pixel sizes.

Wan asked whether his eyes were the problem. They were not — the stylesheet was choosing the softest combination
available on macOS, three times over:

- `-webkit-font-smoothing: antialiased` replaces subpixel rendering with grayscale, so every stem gets thinner and
  lighter;
- `text-rendering: optimizeLegibility` pushes WebKit onto its kerning/ligature path, which at 11–13px is visibly
  the softest of the combinations measured;
- font sizes of 12.5px and 11.5px put glyphs on half pixels.

Rendered side by side (12.5px antialiased+optimizeLegibility vs 13px default) the difference is obvious even in a
screenshot. These are rules about *rendering*, which is why they are checked as rules and not as pixels: this
project has no macOS host to take a Retina reference shot on, so a pixel test here would be measuring Chromium on
Linux, which never uses subpixel antialiasing anyway.
"""

from __future__ import annotations

import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def strip_comments(text: str) -> str:
    text = re.sub(r"/\*.*?\*/", "", text, flags=re.S)
    return re.sub(r"(?m)^\s*//.*$", "", text)
APP_CSS = ROOT / "ui" / "src" / "app.css"
PLUGIN_JS = ROOT / "ui" / "src" / "plugin.js"


class TextRenderingTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        # Comments explain the rule (and name the properties), so judge the declarations, not the prose.
        cls.css = strip_comments(APP_CSS.read_text(encoding="utf-8"))
        cls.plugin = strip_comments(PLUGIN_JS.read_text(encoding="utf-8"))

    def test_nothing_turns_off_subpixel_rendering(self) -> None:
        for name, text in (("app.css", self.css), ("plugin.js", self.plugin)):
            self.assertNotIn(
                "-webkit-font-smoothing",
                text,
                f"{name} overrides font smoothing; on macOS that means grayscale instead of subpixel text",
            )

    def test_nothing_opts_into_the_kerning_path(self) -> None:
        for name, text in (("app.css", self.css), ("plugin.js", self.plugin)):
            self.assertNotIn(
                "text-rendering: optimizeLegibility",
                text,
                f"{name} asks WebKit for kerning and ligatures, which softens small text",
            )

    def test_every_font_size_is_a_whole_number_of_pixels(self) -> None:
        sizes = re.findall(r"font-size:\s*([0-9]*\.?[0-9]+)px", self.css + self.plugin)
        self.assertTrue(sizes, "the stylesheets should set font sizes somewhere")
        fractional = sorted({size for size in sizes if "." in size})
        self.assertEqual(fractional, [], f"half-pixel sizes soften glyphs: {fractional}")

    def test_the_base_size_is_big_enough_to_read_comfortably(self) -> None:
        body = re.search(r"body\s*\{(.*?)\}", self.css, re.S)
        self.assertIsNotNone(body, "the shell should style its body")
        size = re.search(r"font-size:\s*([0-9]+)px", body.group(1))
        self.assertIsNotNone(size, "and set its base text size")
        self.assertGreaterEqual(int(size.group(1)), 13, "12.5px was the soft one; 13 is the floor")


if __name__ == "__main__":
    unittest.main()
