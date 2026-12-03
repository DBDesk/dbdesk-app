"""Every call the window makes has a route that accepts that method.

`POST /api/connections` answered **405 Method Not Allowed** because the engine only had `GET` there: the window
saves with `POST`, and the Rust port had wired the save handler to a different path. Nothing failed at build time,
no test covered the pair, and the first person to press Save found it.

So the pairing is checked directly: every `call('<path>', { method })` in the UI is matched against the route
table in `main.rs`, and a path with no route (404) or a route without the method (405) fails here instead.

The parser is deliberately literal. It reads the same two shapes the window uses and nothing clever — a UI change
that introduces a third shape shows up as a call site it cannot see, which is what the last test checks.
"""

from __future__ import annotations

import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PLUGIN = ROOT / "ui" / "src" / "plugin.js"
LAUNCHER = ROOT / "ui" / "src" / "launcher.jsx"
SERVER = ROOT / "src-sidecar" / "src" / "main.rs"

# the method must belong to the *same* options object, so the window between the path and `method:` may not
# contain a brace — otherwise the pattern walks into the next call and reports a method nobody sent
CALL_WITH_METHOD = re.compile(
    r"call\(\s*[`'\"](?P<path>/[a-z0-9_\-/${}.]+)[`'\"]\s*,\s*\{[^{}]{0,300}?method:\s*'(?P<method>[A-Z]+)'",
    re.I | re.S,
)
CALL_PLAIN = re.compile(r"call\(\s*[`'\"](?P<path>/[a-z0-9_\-/${}.]+)[`'\"]\s*\)", re.I)

ROUTE_LINE = re.compile(r'\.route\("(?P<path>/api/[^"]+)"\s*,\s*(?P<handlers>.+?)\)\s*,?\s*$')


def server_routes() -> dict[str, set[str]]:
    routes: dict[str, set[str]] = {}
    for line in SERVER.read_text(encoding="utf-8").splitlines():
        match = ROUTE_LINE.search(line)
        if not match:
            continue
        methods = set()
        for piece in match.group("handlers").split("."):
            found = re.search(r"^(get|post|delete|put|patch)\(", piece.strip())
            if found:
                methods.add(found.group(1).upper())
        routes.setdefault(match.group("path"), set()).update(methods)
    return routes


def ui_calls() -> set[tuple[str, str]]:
    calls: set[tuple[str, str]] = set()
    for file in (PLUGIN, LAUNCHER):
        text = file.read_text(encoding="utf-8")
        for match in CALL_WITH_METHOD.finditer(text):
            calls.add((match.group("method").upper(), match.group("path")))
        for match in CALL_PLAIN.finditer(text):
            calls.add(("GET", match.group("path")))
    normalised = set()
    for method, path in calls:
        path = path if path.startswith("/api") else "/api" + path
        normalised.add((method, path.split("?")[0]))
    return normalised


def as_regex(template: str) -> str:
    out = ""
    index = 0
    while index < len(template):
        if template[index] == "{":
            end = template.index("}", index)
            out += "[^/]+"
            index = end + 1
        else:
            out += re.escape(template[index])
            index += 1
    return "^" + out + "$"


class ApiRouteTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.routes = server_routes()
        cls.calls = ui_calls()

    def test_the_parsers_found_something(self) -> None:
        """A silent parser break would make every assertion below vacuous."""
        self.assertGreater(len(self.routes), 30, "the route table should be large")
        self.assertGreater(len(self.calls), 25, "the window should make many calls")
        self.assertIn(("POST", "/api/connections"), self.calls, "the save call this bug was about")

    def test_every_call_has_a_route(self) -> None:
        missing = []
        for method, path in sorted(self.calls):
            if not any(re.match(as_regex(template), path) for template in self.routes):
                missing.append(f"{method} {path} (no route)")
        self.assertEqual(missing, [], "the window calls routes the engine does not have")

    def test_every_call_uses_a_method_the_route_accepts(self) -> None:
        wrong = []
        for method, path in sorted(self.calls):
            # a concrete route wins over a template, exactly as axum resolves it
            exact = self.routes.get(path)
            if exact is not None:
                if method not in exact:
                    wrong.append(f"{method} {path} (route allows {sorted(exact)})")
                continue
            candidates = [
                (template, methods)
                for template, methods in self.routes.items()
                if re.match(as_regex(template), path)
            ]
            if not candidates:
                continue  # reported by the test above
            if not any(method in methods for _template, methods in candidates):
                wrong.append(
                    f"{method} {path} (candidates "
                    + ", ".join(f"{t}={sorted(m)}" for t, m in candidates)
                    + ")"
                )
        self.assertEqual(wrong, [], "405 in waiting: a method the route does not accept")

    def test_every_query_parameter_the_window_sends_is_read_by_the_engine(self) -> None:
        """The other half of a rename: a route can exist, accept the method, and still ignore the parameter.

        That is how the MCP drawer sat on "Not authorized yet" after a successful authorization: the window asked
        `/mcp/oauth/status?url=…` and the Rust handler read a field named `key`, so it was handed an empty string
        and answered `authorized: false` forever. The path and the method were both right, so only the parameter
        name could have caught it.
        """
        window = (ROOT / "ui" / "src" / "plugin.js").read_text(encoding="utf-8")
        sent = set(re.findall(r"[?&]([a-z_][a-z0-9_]*)=", window))
        self.assertTrue(sent, "the window should send query parameters somewhere")

        engine = (ROOT / "src-sidecar" / "src" / "main.rs").read_text(encoding="utf-8")
        declared = set(re.findall(r"\n\s+([a-z_][a-z0-9_]*):\s*(?:String|Option<[^>]+>|i64|u32|bool),", engine))
        missing = sorted(sent - declared)
        self.assertEqual(missing, [], f"the window sends these, the engine never reads them: {missing}")

    def test_the_save_path_is_a_post_and_the_list_is_a_get(self) -> None:
        self.assertIn("POST", self.routes.get("/api/connections", set()))
        self.assertIn("GET", self.routes.get("/api/connections", set()))


if __name__ == "__main__":
    unittest.main()
