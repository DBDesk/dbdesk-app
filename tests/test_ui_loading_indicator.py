"""The wait indicator, checked where it is cheap to check: in the source of the UI.

This exists because the behaviour was wrong three times in a row before it was right, and each time the
mistake was invisible from the outside — a flag that a table click never set, a React update that did
not flush while a promise was pending, and finally a badge subscribed to a different copy of the
counter because the bundler emitted this module twice. The invariants below are what actually keeps the
badge honest, so they are asserted rather than trusted.
"""

import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PLUGIN = (ROOT / "ui" / "src" / "plugin.js").read_text()


def between(start_marker: str, end_marker: str) -> str:
    start = PLUGIN.index(start_marker)
    return PLUGIN[start : PLUGIN.index(end_marker, start)]


class LoadingIndicatorTest(unittest.TestCase):
    def test_every_request_is_counted(self):
        """The counter must wrap the one network helper, not a list of remembered call sites."""
        body = between("const call = (path, opts = {}) => {", "/** Ask the server to stop")
        self.assertIn("busyShift(1)", body)
        self.assertIn("busyShift(-1)", body)
        # .finally() would leave a rejected promise unhandled if the caller does not catch; an explicit
        # two-argument .then() settles once either way, which is what the counter needs.
        self.assertIn("settle()", body)
        self.assertGreaterEqual(body.count("settle()"), 3, "increment/decrement must pair on every path")

    def test_the_counter_is_shared_not_per_chunk(self):
        """Two copies of this module once meant the badge watched a different number."""
        self.assertIn("globalThis.__dbdeskBusyStore", PLUGIN)
        self.assertNotRegex(
            PLUGIN, r"^const busy = \{ count: 0", "a module-local counter breaks when the module is split"
        )

    def test_the_badge_is_announced_and_survives_renders(self):
        body = between("function paintBusy() {", "function busyShift(")
        self.assertIn("role', 'status'", body)
        self.assertIn("aria-live', 'polite'", body)
        self.assertIn("document.body", body, "mounted inside the React tree, a re-render can drop it")

    def test_a_short_call_does_not_flash(self):
        self.assertIn("busy.showTimer = setTimeout", PLUGIN)
        self.assertRegex(PLUGIN, r"\}, 150\)", )

    def test_motion_sensitive_users_get_a_slower_spin(self):
        self.assertIn("prefers-reduced-motion", PLUGIN)

    def test_the_three_slow_paths_name_themselves(self):
        for label in ("Loading rows", "Loading more rows", "Running query", "Loading schema"):
            self.assertIn(label, PLUGIN)
        self.assertGreaterEqual(PLUGIN.count("busyHint("), 4)

    def test_a_long_wait_offers_a_stop_that_reaches_the_server(self):
        self.assertIn("dbd-busy-stop", PLUGIN)
        self.assertIn("/api/cancel/", PLUGIN)
        self.assertIn("entry.controller.abort()", PLUGIN, "waiting must end even if the server cannot stop")
        self.assertIn("cancel_token", PLUGIN, "the server needs the name of the request to stop it")

    def test_the_filter_menu_says_which_way_it_compares_case(self):
        # A bare "contains" leaves the answer to the column's collation: case-insensitive on MySQL,
        # case-sensitive on Postgres. The menu therefore names both directions.
        for label in (
            "contains (ignores case)",
            "contains (match case)",
            "starts with (ignores case)",
            "starts with (match case)",
            "ends with (ignores case)",
            "ends with (match case)",
        ):
            self.assertIn(label, PLUGIN)
        self.assertIn("function exportFilter(", PLUGIN, "the _cs suffix must be translated for the API")
        self.assertIn("_cs$/.test(op)", PLUGIN)

    def test_the_newest_request_wins(self):
        """A stale response must not overwrite newer rows, nor lower the flag of a running load."""
        for name in ("dataSeq", "querySeq"):
            self.assertGreaterEqual(
                PLUGIN.count(f"{name}.current"), 3, f"{name} should guard results, errors and the flag"
            )


if __name__ == "__main__":
    unittest.main()
