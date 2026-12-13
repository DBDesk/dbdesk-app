"""The list has to remember which connections refused, or it offers the same silent retry."""
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def source(name: str) -> str:
    return (ROOT / "ui" / "src" / name).read_text()


class ConnectFailureMarkerTest(unittest.TestCase):
    def test_the_record_is_written_on_a_first_connect_failure_and_cleared_on_success(self) -> None:
        plugin = source("plugin.js")
        self.assertIn("markConnectFailed(activeId, message)", plugin)
        self.assertIn("clearConnectFailed(activeId)", plugin)
        # only a connection with nothing loaded yet counts: a failure after data is on screen must not be marked,
        # or every dropped query would leave a permanent scar on the card
        guard = plugin[plugin.index("if (!tree.length) {") :]
        self.assertIn("markConnectFailed", guard[:400])

    def test_the_card_says_so_and_carries_the_reason(self) -> None:
        launcher = source("launcher.jsx")
        self.assertIn("connectFailures()[connection.id]", launcher)
        self.assertIn("title={failed.message", launcher, "a badge without the reason is a nag")

    def test_the_store_is_survivable(self) -> None:
        module = source("connect-failures.js")
        self.assertIn("localStorage", module)
        # a private window throws on setItem; that must not fail the connection itself
        self.assertIn("catch", module)
        self.assertIn("export function connectFailures", module)


if __name__ == "__main__":
    unittest.main()
