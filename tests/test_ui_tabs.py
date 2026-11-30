"""Tabs must survive leaving a database and coming back.

The bug was plain: `switchConnection` emptied the tab list, so opening a table in one database and
later returning to it left nothing behind. What makes it worth a test is the second half — "coming
back" happens by unmounting the whole app (the connections list), so the memory cannot live in a
component at all. These assertions pin that structure, since a future refactor could quietly move it
back inside a `useState` and nothing else would notice.
"""

import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PLUGIN = (ROOT / "ui" / "src" / "plugin.js").read_text()


def between(start_marker: str, end_marker: str) -> str:
    start = PLUGIN.index(start_marker)
    return PLUGIN[start : PLUGIN.index(end_marker, start)]


class TabMemoryTest(unittest.TestCase):
    def test_the_memory_outlives_the_component(self):
        """Returning to a database can unmount the app, so the store must live outside it.

        It used to be localStorage, which was wrong in the packaged app: the sidecar is served from a free
        port, so every launch is a new origin and the store started empty. The plugin module asks the
        shell for a durable store and falls back to localStorage where there is none.
        """
        self.assertIn("uiGet(TABS_KEY)", PLUGIN)
        self.assertIn("uiSet(TABS_KEY", PLUGIN)
        self.assertIn("window.__dbdeskUi", PLUGIN, "the shell owns the durable store")
        self.assertIn("localStorage.getItem(key)", PLUGIN, "…and the plugin build still has a fallback")
        self.assertIn("const TABS_KEY = 'dbdesk.tabs.v1'", PLUGIN)

    def test_a_scope_is_a_connection_and_a_database(self):
        """Two connections both having `main.users` must not share a tab strip."""
        self.assertIn("const tabScopeKey = (connectionId, database) =>", PLUGIN)

    def test_switching_connection_still_remembers_first(self):
        body = between("  const switchConnection = (id) => {", "  const removeOpenConnection")
        self.assertIn("rememberTabs()", body)

    def test_changing_database_inside_a_connection_remembers_first(self):
        body = between("  const pickDb = (database) => {", "  const deleteSelected")
        self.assertIn("rememberTabs()", body)

    def test_one_restore_path_for_every_way_the_scope_changes(self):
        body = between("  // The one place a scope gets restored", "  const pickTable")
        self.assertIn("[activeId, activeDb]", body)
        self.assertIn("recallTabs(", body)
        self.assertIn("reopenRemembered(", body)

    def test_the_grid_comes_back_with_the_tab(self):
        body = between("  const reopenRemembered = (saved) => {", "  const forgetTabs")
        self.assertIn("applyViewState(", body, "filters, sort and page belong to the tab")

    def test_results_are_not_written_to_storage(self):
        body = between("function tabForStorage(tab) {", "let rest = null")
        self.assertIn("query: null", body, "a page of rows does not belong in localStorage")

    def test_closing_a_connection_forgets_its_tabs(self):
        self.assertIn("forgetTabs(id)", PLUGIN)
        self.assertIn("forgetTabs(other)", PLUGIN)


if __name__ == "__main__":
    unittest.main()
