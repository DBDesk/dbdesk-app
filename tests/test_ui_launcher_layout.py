"""The start screen must use the window it is given.

It shipped inside `max-w-[860px]`, so on a 27-inch display the connection list sat in the left third
with a large empty margin beside it. These assertions keep the page fluid and keep the connection cards
sharing the row, because "looks fine on the laptop" is exactly how the fixed width survived this long.
"""

import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
LAUNCHER = (ROOT / "ui" / "src" / "launcher.jsx").read_text()
CSS = (ROOT / "ui" / "src" / "app.css").read_text()


class LauncherWidthTest(unittest.TestCase):
    def test_the_page_is_not_pinned_to_a_laptop_width(self):
        self.assertNotIn("max-w-[860px]", LAUNCHER)
        self.assertIn("max-w-[2100px]", LAUNCHER, "a cap is fine; a laptop-sized one is not")

    def test_connections_share_the_row(self):
        self.assertIn('className="dbd-conn-grid"', LAUNCHER)
        self.assertIn(".dbd-conn-grid {", CSS)
        self.assertIn("display: flex", CSS)
        self.assertIn("flex-wrap: wrap", CSS)
        self.assertIn("flex: 1 1 300px", CSS, "cards share the row instead of sitting at their natural width")

    def test_a_single_group_spreads_instead_of_hugging_the_edge(self):
        """Two connections in one group used to occupy one column of a three-column grid."""
        self.assertIn("groups.length === 1", LAUNCHER)
        self.assertIn("dbd-conn-grid-heading", LAUNCHER)
        self.assertIn(".dbd-conn-grid > .dbd-conn-grid-heading", CSS)

    def test_the_search_hint_stays_with_the_search_field(self):
        """A 560px input with its ⌘⏎ hint pinned to the far right of a 2000px row reads as two things."""
        block_start = LAUNCHER.index('placeholder="Search connections…"')
        before = LAUNCHER[max(0, block_start - 600) : block_start]
        self.assertIn('className="relative w-full max-w-[560px]"', before)
        after = LAUNCHER[block_start : block_start + 900]
        self.assertIn("⏎ open", after)


if __name__ == "__main__":
    unittest.main()
