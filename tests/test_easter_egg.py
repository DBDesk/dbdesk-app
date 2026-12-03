"""The horse: the app's one easter egg, and the rules that keep it a gift.

An easter egg is easy to write and easy to make rude. The failure modes are all boring and all real: it eats a
keystroke somebody needed, it fires while they are typing a query, it leaves an element behind, or it keeps
animating for someone who asked their system for less motion. Each of those is a test here, executed against the
real module through node rather than read as text.
"""

from __future__ import annotations

import json
import re
import subprocess
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
MODULE = ROOT / "ui" / "src" / "easter-egg.js"
MAIN = ROOT / "ui" / "src" / "main.jsx"
APP_CSS = ROOT / "ui" / "src" / "app.css"

# A DOM small enough to be honest: it records what the module does to it.
HARNESS = """
import { installEasterEgg, gallop, inEditableField, prefersReducedMotion } from %(module)s;

const listeners = [];
const created = [];
const body = {
  children: [],
  appendChild(node) { this.children.push(node); node.attached = true; },
  querySelectorAll() { return body.children.filter((n) => n.className && n.className.includes('dbd-horse')); },
};
function makeNode(className = '') {
  const node = {
    className, textContent: '', removed: false,
    handlers: {},
    setAttribute() {},
    addEventListener(name, fn) { this.handlers[name] = fn; },
    remove() { node.removed = true; body.children = body.children.filter((c) => c !== node); },
  };
  created.push(node);
  return node;
}
const document = {
  body,
  createElement() { return makeNode(); },
  querySelectorAll(sel) { return body.querySelectorAll(sel); },
};
let reduced = %(reduced)s;
const window = {
  document,
  matchMedia: () => ({ matches: reduced }),
  addEventListener(name, fn) { listeners.push([name, fn]); },
  removeEventListener(name, fn) {
    const at = listeners.findIndex(([n, f]) => n === name && f === fn);
    if (at >= 0) listeners.splice(at, 1);
  },
};

installEasterEgg(window);
const key = (k, target) => listeners[0][1]({ key: k, target: target || { tagName: 'BODY' } });

const CODE = ['ArrowUp','ArrowUp','ArrowDown','ArrowDown','ArrowLeft','ArrowRight','ArrowLeft','ArrowRight','b','a'];
for (const k of CODE) key(k);
const afterCode = body.children.length;

// a field is not a place for horses
body.children.length = 0;
for (const k of CODE) key(k, { tagName: 'TEXTAREA' });
const afterField = body.children.length;

// a wrong key restarts, and a restart still counts the key that restarted it
body.children.length = 0;
key('ArrowUp'); key('ArrowUp'); key('x'); key('ArrowUp'); key('ArrowUp');
key('ArrowDown'); key('ArrowDown'); key('ArrowLeft'); key('ArrowRight'); key('ArrowLeft'); key('ArrowRight');
key('b'); key('a');
const afterRestart = body.children.length;

// install() hands back a way to stop listening
const before = listeners.length;
const off = installEasterEgg(window);
const during = listeners.length;
off();
const afterUninstall = listeners.length;

// reduced motion still shows something, it just does not travel
body.children.length = 0;
reduced = true;
const still = gallop(document, true);

console.log(JSON.stringify({
  afterCode, afterField, afterRestart,
  installedListeners: before,
  duringInstall: during,
  afterUninstall,
  text: created.length ? created[created.length - 1].textContent : '',
  stillClass: still ? still.className : '',
  isEditable: inEditableField({ tagName: 'INPUT' }) && inEditableField({ isContentEditable: true }) && !inEditableField({ tagName: 'BODY' }),
  removedOnAnimation: (() => {
    body.children.length = 0;
    const node = gallop(document, false);
    const end = node.handlers['animationend'];
    if (typeof end !== 'function') return false;
    end();
    return node.removed === true;
  })(),
}));
"""


class EasterEggTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        source = HARNESS % {"module": json.dumps(str(MODULE)), "reduced": "false"}
        result = subprocess.run(
            ["node", "--input-type=module", "-e", source],
            capture_output=True,
            text=True,
            timeout=120,
        )
        if result.returncode != 0:
            raise AssertionError(f"the module could not run: {result.stderr[-2000:]}")
        cls.report = json.loads(result.stdout)
        cls.main = MAIN.read_text(encoding="utf-8")
        cls.css = APP_CSS.read_text(encoding="utf-8")
        cls.module = MODULE.read_text(encoding="utf-8")

    def test_the_sequence_puts_a_horse_on_the_screen(self) -> None:
        self.assertEqual(self.report["afterCode"], 1, "the Konami code must summon exactly one horse")
        self.assertEqual(self.report["text"], "🐴", "and it must be the mark the brand already uses")

    def test_it_never_fires_while_somebody_is_typing(self) -> None:
        self.assertEqual(self.report["afterField"], 0, "a textarea is where people type 'b' and 'a' on purpose")
        self.assertTrue(self.report["isEditable"], "input, contenteditable and plain elements must be told apart")

    def test_a_wrong_key_restarts_the_sequence(self) -> None:
        self.assertEqual(self.report["afterRestart"], 1, "a typo mid-code must not poison the next attempt")

    def test_it_does_not_eat_keystrokes(self) -> None:
        # comments explain the rule, so judge the code, not the prose around it
        code = re.sub(r"/\*.*?\*/", "", self.module, flags=re.S)
        code = re.sub(r"//.*", "", code)
        self.assertNotIn("preventDefault", code, "the egg must never swallow a shortcut")
        self.assertNotIn("stopPropagation", code, "and must never stop one reaching the app")

    def test_it_leaves_nothing_behind(self) -> None:
        self.assertTrue(self.report["removedOnAnimation"], "the element must delete itself when the animation ends")
        self.assertIn("setTimeout", self.module, "and on a timer, because a hidden window fires no animation event")

    def test_uninstalling_stops_the_listener(self) -> None:
        self.assertEqual(self.report["installedListeners"], 1, "installing adds exactly one listener")
        self.assertEqual(self.report["duringInstall"], 2, "a second install adds one more, not two")
        self.assertEqual(self.report["afterUninstall"], 1, "and its cleanup removes exactly its own")

    def test_it_writes_nothing_and_reads_nothing(self) -> None:
        for forbidden in ("localStorage", "sessionStorage", "invoke(", "fetch("):
            self.assertNotIn(forbidden, self.module, f"an easter egg must not touch {forbidden}")

    def test_reduced_motion_gets_a_horse_that_does_not_travel(self) -> None:
        self.assertIn("prefers-reduced-motion", self.module)
        self.assertIn("dbd-horse--still", self.report["stillClass"], "the quiet version is a different class")
        self.assertIn("@media (prefers-reduced-motion: reduce)", self.css)

    def test_the_animation_only_moves_what_the_gpu_can_move(self) -> None:
        keyframes = re.findall(r"@keyframes (dbd-gallop|dbd-horse-still) \{(.*?)\n\}", self.css, re.S)
        self.assertEqual(len(keyframes), 2, "both the gallop and the still version must exist")
        for name, body in keyframes:
            for forbidden in ("width", "height", "top:", "left:", "right:", "bottom:", "margin", "padding"):
                self.assertNotIn(forbidden, body, f"@keyframes {name} animates {forbidden!r}, which forces layout")

    def test_the_shell_installs_it(self) -> None:
        self.assertIn("import { installEasterEgg } from './easter-egg.js'", self.main)
        self.assertIn("useEffect(() => installEasterEgg(window), [])", self.main,
                      "installed once for the life of the window, and cleaned up on unmount")


if __name__ == "__main__":
    unittest.main()
