"""The restart after an update must not depend on a file that the update just replaced.

The UI is served from inside the app bundle (`sidecar/dbdesk-server/ui`). Installing an update replaces that
folder, so a module first requested *after* the install asks for a chunk filename that no longer exists — macOS
WebKit reports exactly "Importing a module script failed." and the app keeps running the old version until the
person quits and reopens it.

The rule, therefore: the module that restarts the app is loaded at launch, and the code on the update path never
opens a fresh dynamic import of it. `plugin-process` is remembered after the first load, so the later call
resolves from the module registry instead of the network.
"""

from __future__ import annotations

import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
UI = ROOT / "ui" / "src"

PROCESS_IMPORT = re.compile(r"import\('@tauri-apps/plugin-process'\)")


def source(name: str) -> str:
    return (UI / name).read_text(encoding="utf-8")


class RestartAfterUpdateTest(unittest.TestCase):
    def test_the_process_module_is_loaded_once_and_remembered(self) -> None:
        updates = source("updates.js")
        self.assertEqual(
            len(PROCESS_IMPORT.findall(updates)),
            1,
            "plugin-process must be imported in exactly one place: the cached loader",
        )
        self.assertIn("rememberedProcess", updates, "the loaded module has to be kept, not re-imported")

        # the loader is the only place that may import it
        loader_at = updates.index("export async function processModule()")
        match = PROCESS_IMPORT.search(updates)
        assert match is not None, "the single import must exist"
        self.assertGreater(match.start(), loader_at, "the single import belongs inside processModule()")

    def test_restarting_uses_the_remembered_module(self) -> None:
        updates = source("updates.js")
        body = updates[updates.index("export async function relaunchApp()") : updates.index("let rememberedProcess")]
        self.assertIn("processModule()", body, "relaunchApp must go through the cached loader")
        self.assertIsNone(PROCESS_IMPORT.search(body), "relaunchApp must not import the module itself")

    def test_the_update_path_outside_updates_js_never_imports_it(self) -> None:
        for name in ("launcher.jsx", "update-pill.jsx"):
            self.assertIsNone(
                PROCESS_IMPORT.search(source(name)),
                f"{name} must not import plugin-process directly; that import would run after the bundle swap",
            )

    def test_the_preload_runs_at_launch(self) -> None:
        main = source("main.jsx")
        self.assertIn("preloadUpdateModules()", main, "main.jsx must preload while the files still exist")
        self.assertIn("from './updates.js'", main)
        # and the preload itself is a no-op outside the desktop app, where the plugin does not exist
        self.assertIn("if (!isDesktopApp()) return", source("updates.js"))

    def test_a_failed_restart_is_not_reported_as_a_failed_update(self) -> None:
        launcher = source("launcher.jsx")
        self.assertIn("quit and open DB Desk again", launcher, "the message must name the thing that works")
        # The download itself is shared now (one release, one fetch), so the launcher awaits `downloadOnce`.
        download = launcher.index("await downloadOnce(update)")
        flag = launcher.index("installed = true")
        self.assertLess(download, flag, "the install flag is set after the install resolves, not before")
        self.assertIn("installed", launcher[flag : flag + 400], "the message must depend on that flag")


class OneDownloadTest(unittest.TestCase):
    """Three surfaces used to fetch the same release at once and report two different percentages."""

    def test_only_updates_js_calls_download_and_install(self) -> None:
        for name in ("launcher.jsx", "settings-dialog.jsx", "update-pill.jsx"):
            self.assertNotIn(
                "downloadAndInstall",
                source(name),
                f"{name} must go through downloadOnce, or the same release is fetched twice",
            )
        self.assertIn("downloadAndInstall", source("updates.js"))

    def test_the_shared_download_is_single_flight(self) -> None:
        updates = source("updates.js")
        body = updates[updates.index("export function downloadOnce") :]
        self.assertIn("if (inFlight) return inFlight", body, "a second caller must join the running download")

    def test_one_check_is_shared_too(self) -> None:
        updates = source("updates.js")
        body = updates[updates.index("export function checkOnce") :]
        self.assertIn("if (!force && pendingCheck) return pendingCheck", body)


if __name__ == "__main__":
    unittest.main()
