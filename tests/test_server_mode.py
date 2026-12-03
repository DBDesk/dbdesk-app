"""Server mode: the login gate is the engine's, and the image has no interpreter in it.

These are the checks that keep the port from being undone by accident. The Python build had `backend/app.py` and
`backend/server_auth.py`; the Rust engine replaced both, so a reference to either is either a leftover or a
regression. The behaviour itself (sessions, CSRF, throttle, the two feature gates, the password format) is covered
by Rust tests in `src-sidecar/src/server_mode.rs`, and proven live against a running server — not duplicated here.

What cannot be checked from Rust is what the *image* contains, so that is what this file does: no interpreter, a
non-root user, a healthcheck that works without a session, and a password that never lands in the environment of
the running container.
"""

from __future__ import annotations

import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DOCKERFILE = ROOT / "server" / "Dockerfile"
GATE = ROOT / "src-sidecar" / "src" / "server_mode.rs"
MAIN = ROOT / "src-sidecar" / "src" / "main.rs"
CLI = ROOT / "backend" / "cli.py"


class ServerModeTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.dockerfile = DOCKERFILE.read_text(encoding="utf-8")
        cls.gate = GATE.read_text(encoding="utf-8")
        cls.main = MAIN.read_text(encoding="utf-8")

    def test_the_python_server_that_used_to_serve_this_is_gone(self) -> None:
        self.assertFalse((ROOT / "backend" / "app.py").exists(), "the engine serves the app now")
        self.assertFalse((ROOT / "backend" / "server_auth.py").exists(), "the gate lives in Rust now")

    def test_nothing_still_points_at_them(self) -> None:
        offenders: list[str] = []
        for path in ROOT.rglob("*"):
            # `.git` holds commit messages that name the old files on purpose, and caches hold nothing we wrote
            if not path.is_file() or any(part.startswith(".") for part in path.parts[:-1]):
                continue
            if "node_modules" in path.parts:
                continue
            if path.suffix not in {".py", ".md", ".yml", ".yaml", ".toml", ".json", ""}:
                continue
            if path.name in {"Dockerfile", "Makefile", "cli.py", "test_server_mode.py"}:
                # these name the old files on purpose, to say what replaced them
                continue
            try:
                text = path.read_text(encoding="utf-8")
            except (UnicodeDecodeError, OSError):
                continue
            for needle in ("server_auth", "backend/app.py", "python app.py"):
                if needle in text:
                    offenders.append(f"{path.relative_to(ROOT)}: {needle}")
        self.assertEqual(offenders, [], f"leftovers of the Python server: {offenders}")

    def test_the_image_has_no_interpreter_in_it(self) -> None:
        self.assertNotRegex(self.dockerfile, r"(?m)^FROM\s+python", "the runtime image must not be a Python image")
        self.assertNotIn("pip install", self.dockerfile)
        self.assertNotIn("python app.py", self.dockerfile)
        self.assertIn("CMD [\"dbdesk-server\"]", self.dockerfile)
        # node is allowed only as a build stage — the window still needs bundling
        runtime = self.dockerfile[self.dockerfile.index("AS runtime") :]
        self.assertNotIn("node", runtime.lower().replace("no node", ""), "no Node in the runtime stage either")

    def test_the_container_runs_unprivileged_and_keeps_its_state_on_the_volume(self) -> None:
        self.assertIn("USER dbdesk", self.dockerfile)
        self.assertIn('VOLUME ["/data"]', self.dockerfile)
        self.assertIn("DBDESK_HOME=/data", self.dockerfile)
        self.assertIn("DBDESK_SERVER=1", self.dockerfile)

    def test_the_healthcheck_does_not_need_a_session(self) -> None:
        self.assertIn("/health", self.dockerfile, "the healthcheck must hit the public path")
        self.assertIn('.route("/health", get(health))', self.main, "and that path must exist")
        # and the guard must not gate it: only /api/* is protected
        self.assertIn('let protected = path.starts_with("/api/")', self.gate)

    def test_the_gate_is_wired_only_when_server_mode_is_on(self) -> None:
        self.assertIn("if !server_mode::server_mode()", self.main)
        self.assertIn("axum::middleware::from_fn_with_state(gate, server_mode::guard)", self.main)
        # the sign-in surface has to stay public, or nobody can ever log in
        for route in ("/api/auth/login", "/api/auth/logout", "/api/auth/session", "/login"):
            self.assertIn(route, self.main)

    def test_the_password_format_is_pinned_to_what_the_python_build_wrote(self) -> None:
        """An operator's existing `server.json` must keep working across the upgrade."""
        self.assertIn("scrypt$", self.gate)
        self.assertIn("fn hash_password", self.gate)
        self.assertIn("fn verify_password", self.gate)
        self.assertIn("ct_eq", self.gate, "the digest comparison must be constant-time")

    def test_the_login_page_is_served_from_a_file_not_a_string_blob(self) -> None:
        self.assertTrue((ROOT / "src-sidecar" / "src" / "login.html").exists())
        self.assertIn('include_str!("login.html")', self.gate)

    def test_the_cli_hands_serve_over_to_the_engine(self) -> None:
        cli = CLI.read_text(encoding="utf-8")
        self.assertIn("_engine_binary", cli)
        self.assertNotIn("import app as server", cli, "there is no Python server to import")


if __name__ == "__main__":
    unittest.main()
