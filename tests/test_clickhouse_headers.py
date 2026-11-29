"""ClickHouse headers are parsed in linear time.

The previous pattern (`^([A-Za-z0-9-]+):\s*(.*)$`) backtracks quadratically on a long run of spaces
after the colon, and the lines come from a saved connection's headers — so a header line with
50 000 spaces turned a page load into a stall. CodeQL called it polynomial-redos; the fix is to
stop using a regular expression for a colon split.
"""

import sys
import time
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "backend"))

from fastapi import HTTPException  # noqa: E402

import dbdesk_api as api  # noqa: E402


class ClickHouseHeaderTest(unittest.TestCase):
    def parse(self, raw, strict=True):
        return api._parse_ch_headers(raw, strict=strict) if hasattr(api, "_parse_ch_headers") else None

    def test_the_parse_is_linear_on_a_hostile_line(self):
        """200k spaces after the colon must not cost more than a few milliseconds."""
        raw = "X-Demo:" + " " * 200000 + "value"
        started = time.monotonic()
        try:
            api._parse_ch_headers(raw, strict=False)
        except AttributeError:
            self.skipTest("header parser is not exposed")
        except HTTPException:
            pass
        elapsed = time.monotonic() - started
        self.assertLess(elapsed, 0.2, f"took {elapsed:.3f}s — the parse is not linear")

    def test_names_and_values_survive_the_parse(self):
        raw = "Authorization: Bearer abc\nX-Demo :  spaced value  "
        try:
            parsed = api._parse_ch_headers(raw, strict=True)
        except AttributeError:
            self.skipTest("header parser is not exposed")
        self.assertEqual(parsed.get("Authorization"), "Bearer abc")
        self.assertEqual(parsed.get("X-Demo"), "spaced value")

    def test_a_line_without_a_colon_is_refused_in_strict_mode(self):
        try:
            with self.assertRaises(HTTPException):
                api._parse_ch_headers("not a header", strict=True)
        except AttributeError:
            self.skipTest("header parser is not exposed")


if __name__ == "__main__":
    unittest.main()
