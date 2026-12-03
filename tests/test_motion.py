"""Motion in DB Desk: present, short, and switched off when the system asks.

The rule this guards is narrow on purpose. Motion earns its place only if it is:

- **on the GPU** — opacity and transform, never width/height/top/left, so a frame never re-lays-out the grid;
- **short** — 70–210 ms; anything longer is felt while working, which is the opposite of fluid;
- **one curve** — a single decelerating easing token, so panels and dialogs feel like the same app;
- **optional** — `prefers-reduced-motion: reduce` turns all of it off, not just some of it;
- **applied** — a stylesheet full of unused classes is not motion, it is litter.

The last point is what fails most often, so it is checked here: every animated class has a call site.
"""

from __future__ import annotations

import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PLUGIN = ROOT / "ui" / "src" / "plugin.js"
APP_CSS = ROOT / "ui" / "src" / "app.css"


class MotionTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.plugin = PLUGIN.read_text(encoding="utf-8")
        cls.css = APP_CSS.read_text(encoding="utf-8")

    def test_motion_moves_what_the_gpu_can_move(self) -> None:
        keyframes = re.findall(r"@keyframes [^{]+\{(.*?)\}\s*\}", self.plugin, re.S)
        self.assertTrue(keyframes, "the app should define its own keyframes")
        for body in keyframes:
            for forbidden in ("width", "height", "top:", "left:", "right:", "bottom:", "margin", "padding"):
                self.assertNotIn(
                    forbidden,
                    body,
                    f"a keyframe animates {forbidden!r}, which forces layout on every frame",
                )

    def test_durations_are_short_and_come_from_tokens(self) -> None:
        for token, value in (("--dbd-fast", "110ms"), ("--dbd-base", "170ms"), ("--dbd-slow", "210ms")):
            self.assertIn(f"{token}: {value}", self.plugin, f"{token} must be {value}")
        # no long animations hiding in a rule
        for duration in re.findall(r"animation:[^;]*?(\d+)ms", self.plugin):
            self.assertLessEqual(int(duration), 400, f"{duration}ms is too long to feel like a response")

    def test_there_is_one_easing_curve(self) -> None:
        curves = set(re.findall(r"cubic-bezier\([^)]*\)", self.plugin))
        self.assertEqual(len(curves), 1, f"one curve for the whole app, found {curves}")

    def test_reduced_motion_turns_everything_off(self) -> None:
        for name, text in (("plugin.js", self.plugin), ("app.css", self.css)):
            block = re.search(r"@media \(prefers-reduced-motion: reduce\)\s*\{(.*?)\n\}", text, re.S)
            self.assertIsNotNone(block, f"{name} must honour reduced motion")
            body = block.group(1) if block else ""
            self.assertIn("none", body, f"{name}: the reduced-motion block must actually remove motion")

    def test_the_animated_classes_have_call_sites(self) -> None:
        """A class that is defined and never used is not motion — and hides the fact that nothing moves."""
        for klass in ("dbd-dialog-veil", "dbd-dialog"):
            self.assertIn(f"'{klass}", self.plugin, f"{klass} is defined in CSS but never applied")
        # the drawer panel is applied by the many sheets that share it
        self.assertGreaterEqual(self.plugin.count("dbd-drawer-panel flex"), 5, "the drawer animation needs call sites")
        # and the busy overlay, created in script, carries its own animation
        self.assertIn("dbdesk-busy-in", self.plugin)

    def test_every_class_the_stylesheet_invents_is_used_somewhere(self) -> None:
        """Catches the other half of the same mistake: a rule that looks like motion but is attached to nothing."""
        defined = set(re.findall(r"\n\.(dbd-[a-z0-9-]+)[ ,{:]", self.plugin))
        unused = sorted(
            name
            for name in defined
            if f"'{name}" not in self.plugin and f'"{name}' not in self.plugin and f" {name} " not in self.plugin
        )
        self.assertEqual(unused, [], f"defined in CSS but never applied: {unused}")

    def test_the_shell_animates_its_own_chrome_only(self) -> None:
        """The rule is about *chrome* — the frame a person stares at all day — not about the whole file.

        The window's own furniture gets one entrance and nothing else. The easter egg is not furniture: it appears
        once, by invitation, and leaves. It is still held to the same curve-and-transform rule, which
        `tests/test_easter_egg.py` checks, so this test counts the chrome animations and names the exception
        rather than letting the file grow a set of decorative keyframes.
        """
        self.assertIn("dbd-shell-in", self.css)
        horse_names = {"dbd-gallop", "dbd-horse-still"}
        chrome = [name for name in re.findall(r"@keyframes ([a-z0-9-]+)", self.css) if name not in horse_names]
        self.assertLessEqual(len(chrome), 1, f"the shell should have one chrome animation, not a set: {chrome}")
        horse = [name for name in re.findall(r"@keyframes ([a-z0-9-]+)", self.css) if name in horse_names]
        self.assertTrue(horse, "if the horse exists its keyframes must be here")
        self.assertEqual(
            sorted(horse), ["dbd-gallop", "dbd-horse-still"], "the moving horse and the quiet one, nothing else"
        )


if __name__ == "__main__":
    unittest.main()
