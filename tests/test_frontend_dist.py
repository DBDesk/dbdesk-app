"""The Tauri shell must be analysable — and buildable — without a UI bundle already on disk.

`tauri::generate_context!()` panics when `frontendDist` does not exist:

    The `frontendDist` configuration is set to "../ui/dist" but this path doesn't exist

`ui/dist/` is built, not committed, so that is the state of every fresh clone — which is why CodeQL's Rust extractor
reported `macro expansion failed: the macro 'tauri::generate_context' expands to ERROR but a Expr was expected` on
the `.build(tauri::generate_context!())` line. The fix is in `src-tauri/build.rs`, which writes a placeholder page
before the macro is expanded. These checks keep that fix honest:

- the build script must still do it (a future `build.rs` rewrite must not quietly drop it);
- it must fill **the path the config actually points at** — two copies of `../ui/dist` in two files drift;
- the placeholder must say what to run, because its whole job is to replace a panic with an instruction.
"""

from __future__ import annotations

import json
import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
BUILD_RS = ROOT / "src-tauri" / "build.rs"
CONFIG = ROOT / "src-tauri" / "tauri.conf.json"


class FrontendDistTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.build = BUILD_RS.read_text(encoding="utf-8")
        cls.config = json.loads(CONFIG.read_text(encoding="utf-8"))
        cls.frontend_dist = cls.config["build"]["frontendDist"]

    def test_the_build_script_still_creates_the_frontend_directory(self) -> None:
        self.assertIn("ensure_frontend_dist()", self.build, "build.rs must call it")
        self.assertIn("fn ensure_frontend_dist", self.build, "and it must exist")
        self.assertLess(
            self.build.index("ensure_frontend_dist();"),
            self.build.index("tauri_build::build()"),
            "the placeholder has to be in place before tauri-build runs",
        )

    def test_it_fills_the_directory_the_config_points_at(self) -> None:
        # the config says "../ui/dist"; the build script must mean the same directory
        expected = self.frontend_dist.replace("../", "")
        self.assertIn(
            expected,
            self.build,
            f"build.rs does not mention {expected!r}, the frontendDist the app is configured with",
        )

    def test_an_existing_bundle_is_never_overwritten(self) -> None:
        self.assertIn("if index.exists()", self.build, "a real build must be left alone")
        self.assertIn("return;", self.build)

    def test_the_placeholder_tells_a_person_what_to_run(self) -> None:
        self.assertIn("npm --prefix ui run build", self.build, "the page must name the command that fills it")
        self.assertIn("This build has no window in it", self.build)

    def test_the_reason_is_written_down_next_to_the_code(self) -> None:
        # the next person to touch build.rs needs to know why a placeholder exists at all
        self.assertIn("frontendDist", self.build)
        self.assertIn("CodeQL", self.build)


if __name__ == "__main__":
    unittest.main()
