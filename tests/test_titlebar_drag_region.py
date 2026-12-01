"""The window frame has to look like a frame.

Wan: "bila aku nak gerakkan window tu, aku susah nak agak, dekat bahagian mana untuk aku klik". On macOS
the system title bar had become near-transparent, so the only draggable strip looked exactly like the
toolbar under it. The fix is a band of our own: one shade off the toolbar, a hairline beneath it, the whole
band registered with Tauri as the drag region, and the traffic lights floating over its left.

The two ways this can go wrong are silent: the band appears in a browser tab (where there is no window to
drag), and the band zooms with the content, dragging the traffic lights down the window at 200%.
"""

import json
import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
MAIN = (ROOT / "ui" / "src" / "main.jsx").read_text(encoding="utf-8")
CSS = (ROOT / "ui" / "src" / "app.css").read_text(encoding="utf-8")
BASE = json.loads((ROOT / "src-tauri" / "tauri.conf.json").read_text(encoding="utf-8"))
MACOS = json.loads((ROOT / "src-tauri" / "tauri.macos.conf.json").read_text(encoding="utf-8"))


class WindowConfigTest(unittest.TestCase):
    def test_macos_window_uses_an_overlay_title_bar(self):
        window = MACOS["app"]["windows"][0]
        self.assertEqual(window["titleBarStyle"], "Overlay")
        self.assertTrue(window["hiddenTitle"], "our own band replaces the system title")
        self.assertIn("trafficLightPosition", window)

    def test_other_platforms_keep_their_native_frame(self):
        """The macOS overlay must not leak: Windows and Linux still get real window controls."""
        self.assertEqual(BASE["app"]["windows"], [])

    def test_bundle_identifier_and_updater_are_untouched(self):
        self.assertEqual(BASE["identifier"], "com.wzul.dbdesk")
        self.assertIn("github.com/wzul/dbdesk-app/releases", BASE["plugins"]["updater"]["endpoints"][0])

    def test_traffic_lights_sit_inside_the_band(self):
        window = MACOS["app"]["windows"][0]
        bar = 40
        self.assertLess(window["trafficLightPosition"]["y"], bar)
        self.assertLess(window["trafficLightPosition"]["x"], 96)


class TitleBarUiTest(unittest.TestCase):
    def test_the_band_only_exists_in_the_packaged_app_on_a_mac(self):
        at = MAIN.index("function TitleBar()")
        block = MAIN[at : at + 1400]
        self.assertIn("Boolean(window.__TAURI_INTERNALS__)", block)
        self.assertIn("isMacOS()", block)
        self.assertIn("if (!shown) return null", block)

    def test_the_whole_band_is_the_drag_region(self):
        at = MAIN.index("function TitleBar()")
        block = MAIN[at : at + 1400]
        self.assertIn("data-tauri-drag-region", block)
        self.assertIn("className=\"dbd-titlebar\"", block)
        # the title text must not swallow the drag, or the middle of the band stops working
        self.assertIn("dbd-titlebar-title\" data-tauri-drag-region", block)

    def test_double_click_zooms_like_a_title_bar(self):
        at = MAIN.index("function TitleBar()")
        block = MAIN[at : at + 1400]
        self.assertIn("onDoubleClick={zoom}", block)
        self.assertIn("toggleMaximize()", block)

    def test_the_band_is_rendered_above_the_app(self):
        self.assertIn("<TitleBar />", MAIN)
        self.assertLess(MAIN.index("<TitleBar />"), MAIN.index("<Shell />"))


class TitleBarStyleTest(unittest.TestCase):
    def band(self):
        at = CSS.index(".dbd-titlebar {")
        return CSS[at : at + 900]

    def test_it_reads_as_a_frame_not_a_toolbar(self):
        band = self.band()
        self.assertIn("background: var(--ui-titlebar-bg, #eceef2)", band)
        self.assertIn("border-bottom: 1px solid var(--ui-titlebar-stroke", band)
        self.assertIn("font-weight: 600", self.band() + CSS[CSS.index(".dbd-titlebar-title") :][:260])

    def test_it_leaves_room_for_the_traffic_lights_at_any_zoom(self):
        block = self.band()
        match = re.search(r"padding: 0 (\d+)px", block)
        self.assertIsNotNone(match, "the band must reserve space for the traffic lights")
        padding = int(match.group(1))
        smallest_zoom = 0.8
        self.assertGreaterEqual(padding * smallest_zoom, 68, "traffic lights are ~68px wide")

    def test_the_band_does_not_zoom_with_the_content(self):
        self.assertIn("zoom: var(--dbdesk-titlebar-zoom, 1)", self.band())
        at = MAIN.index("async function applyZoom")
        block = MAIN[at : at + 700]
        self.assertIn("'--dbdesk-titlebar-zoom', String(1 / value)", block)

    def test_dark_mode_has_its_own_shade(self):
        self.assertIn("@media (prefers-color-scheme: dark)", CSS)
        dark = CSS[CSS.index("@media (prefers-color-scheme: dark)") :][:600]
        self.assertIn(".dbd-titlebar", dark)


if __name__ == "__main__":
    unittest.main()
