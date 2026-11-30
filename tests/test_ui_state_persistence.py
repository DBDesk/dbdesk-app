"""What the window remembers has to survive a new port.

The packaged app is served from a sidecar on a *free* port, so every launch opens a new origin — and
localStorage is per origin. That is why the zoom level, the last connection and the open tabs were all
forgotten on restart: one cause, three complaints. The durable copy lives in the sidecar's data folder and
the browser keeps a cache.

These tests cover the endpoint (merge, size cap, atomic 0600 write) and the rule that matters in the UI
source: no call site may go back to localStorage directly for state that is supposed to persist.
"""

import json
import os
import stat
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "backend"))

PLUGIN = (ROOT / "ui" / "src" / "plugin.js").read_text()
MAIN = (ROOT / "ui" / "src" / "main.jsx").read_text()
STORE = (ROOT / "ui" / "src" / "ui-state.js").read_text()


class EndpointTest(unittest.TestCase):
    def setUp(self):
        self.home = tempfile.mkdtemp(prefix="dbdesk-uistate-")
        self.previous = os.environ.get("DBDESK_HOME")
        os.environ["DBDESK_HOME"] = self.home
        import importlib
        import mcp_gateway

        self.gateway = importlib.reload(mcp_gateway)

    def tearDown(self):
        if self.previous is None:
            os.environ.pop("DBDESK_HOME", None)
        else:
            os.environ["DBDESK_HOME"] = self.previous

    def call(self, method, body=None):
        import asyncio

        handler = self.gateway.get_ui_state if method == "GET" else self.gateway.set_ui_state
        return asyncio.run(handler() if body is None else handler(body))

    def test_an_empty_store_is_an_empty_object(self):
        self.assertEqual(self.call("GET"), {})

    def test_writes_merge_instead_of_replacing(self):
        self.call("POST", {"dbdesk.zoom": "1.5"})
        state = self.call("POST", {"dbdesk.activeConnection": "abc123"})
        self.assertEqual(state["dbdesk.zoom"], "1.5")
        self.assertEqual(state["dbdesk.activeConnection"], "abc123")

    def test_the_file_is_private_and_written_atomically(self):
        self.call("POST", {"dbdesk.zoom": "1.25"})
        path = self.gateway._ui_state_path()
        self.assertTrue(path.exists())
        mode = stat.S_IMODE(path.stat().st_mode)
        self.assertEqual(mode, 0o600)
        self.assertFalse(path.with_suffix(".tmp").exists())

    def test_non_string_values_are_refused(self):
        state = self.call("POST", {"dbdesk.zoom": 1.5, "dbdesk.tabs.v1": ["a"]})
        self.assertEqual(state, {})

    def test_the_store_cannot_grow_without_bound(self):
        for index in range(60):
            self.call("POST", {f"key{index}": "x" * 12000})
        path = self.gateway._ui_state_path()
        self.assertLessEqual(path.stat().st_size, self.gateway.UI_STATE_LIMIT + 4096)

    def test_a_corrupt_file_reads_as_empty_rather_than_crashing(self):
        path = Path(self.home) / "data" / "ui-state.json"
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text("{oops", encoding="utf-8")
        self.assertEqual(self.call("GET"), {})


class SourceRuleTest(unittest.TestCase):
    def test_the_shell_hydrates_before_the_first_paint(self):
        self.assertIn("await hydrateUiState()", MAIN)
        self.assertLess(MAIN.index("await hydrateUiState()"), MAIN.index("createRoot("))

    def test_the_shell_publishes_the_store_for_the_plugin_module(self):
        self.assertIn("window.__dbdeskUi = { get: uiGet, set: uiSet }", MAIN)

    def test_zoom_no_longer_touches_localstorage_directly(self):
        self.assertNotIn("localStorage.setItem(ZOOM_KEY", MAIN)
        self.assertNotIn("localStorage.getItem(ZOOM_KEY)", MAIN)
        self.assertIn("uiSet(ZOOM_KEY", MAIN)

    def test_the_plugin_module_keeps_a_fallback_but_prefers_the_shell(self):
        self.assertIn("window.__dbdeskUi", PLUGIN)
        self.assertIn("localStorage.getItem(key)", PLUGIN)

    def test_no_persistent_state_was_left_on_bare_localstorage(self):
        """Tabs, connection, database map, widths: all of it used to be origin-scoped and lost."""
        for key in (
            "dbdesk.tabs.v1",
            "dbdesk.activeConnection",
            "dbdesk.openConnections",
            "dbdesk.sidebarWidth",
            "dbdesk.showColumnTypes",
        ):
            self.assertIn(key, PLUGIN)
        # only the shim itself and a comment may mention localStorage in the module
        shim_lines = {
            "      return localStorage.getItem(key)",
            "      localStorage.setItem(key, value)",
        }
        offenders = [
            line
            for line in PLUGIN.splitlines()
            if "localStorage." in line and line not in shim_lines and not line.strip().startswith("//")
        ]
        self.assertEqual(offenders, [], "state that must survive a restart belongs in the durable store")

    def test_the_store_batches_its_writes(self):
        self.assertIn("setTimeout(flush, 250)", STORE, "dragging a sidebar must not post per pixel")


if __name__ == "__main__":
    unittest.main()
