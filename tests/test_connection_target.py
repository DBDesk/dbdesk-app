"""Where a connection is, as one line — and the two strings that were wrong.

The connection list printed `host:port/database` for every engine, so a DuckDB file read `:///tmp/a.duckdb` and a
libSQL endpoint read `http://127.0.0.1:58888:/`. Those two exact strings are the regression cases below.

The rule lives in `ui/src/connection-target.js` because the shape is a property of the engine. It is plain ES
with no imports, so node can load it here without a bundler — and the assertions run against the real module,
not a copy of its logic.
"""

from __future__ import annotations

import json
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
MODULE = ROOT / "ui" / "src" / "connection-target.js"

# kind, fields, expected target
CASES = [
    ("a duckdb file is its path", "duckdb", {"dbname": "/tmp/analytics.duckdb"}, "/tmp/analytics.duckdb"),
    ("a sqlite file is its path", "sqlite", {"dbname": "/tmp/enginehome/data/writable.db"}, "/tmp/enginehome/data/writable.db"),
    ("a libsql endpoint is its url with the port", "libsql", {"host": "http://127.0.0.1", "port": 58888}, "http://127.0.0.1:58888"),
    ("a libsql url that already has a port keeps one port", "libsql", {"host": "https://db.example.com:8080", "port": 8080}, "https://db.example.com:8080"),
    ("an http gateway is its url", "http", {"http_url": "https://api.example.com/query"}, "https://api.example.com/query"),
    ("an mcp server names the server, without repeating its kind", "mcp", {"mcp_url": "https://mcp.example.com/mcp"}, "https://mcp.example.com/mcp"),
    ("a postgres server is host:port/db", "postgres", {"host": "127.0.0.1", "port": 5432, "dbname": "demo"}, "127.0.0.1:5432/demo"),
    ("a server with no database drops the slash", "mssql", {"host": "10.0.0.4", "port": 1433, "dbname": ""}, "10.0.0.4:1433"),
    ("a server with no host does not print a colon", "postgres", {"host": "", "port": 0, "dbname": "demo"}, "demo"),
    ("redis keeps port zero out of the line", "redis", {"host": "127.0.0.1", "port": 0, "dbname": "0"}, "127.0.0.1/0"),
]

# kind, fields, expected header line
ENDPOINTS = [
    ("a file has no user to name", "duckdb", {"dbname": "/tmp/a.duckdb", "user": "duckdb"}, "/tmp/a.duckdb"),
    ("a server names its user", "postgres", {"host": "127.0.0.1", "port": 5432, "dbname": "demo", "user": "wanzul"}, "wanzul@127.0.0.1:5432/demo"),
    ("a url engine does not name a user", "libsql", {"host": "http://127.0.0.1", "port": 58888, "user": "token"}, "http://127.0.0.1:58888"),
]

SCRIPT = """
import {{ connectionTarget, connectionEndpoint }} from {module};
const cases = {cases};
const endpoints = {endpoints};
const target = cases.map(([label, kind, fields, want]) => [label, connectionTarget({{ kind, ...fields }}), want]);
const endpoint = endpoints.map(([label, kind, fields, want]) => [label, connectionEndpoint({{ kind, ...fields }}), want]);
console.log(JSON.stringify({{ target, endpoint }}));
"""

# plugin.js cannot import the module (it is copied verbatim into the Hermes plugin), so it carries a copy of the
# rule between these markers. The test lifts that block, runs it, and compares — behaviour, not text.
PLUGIN = ROOT / "ui" / "src" / "plugin.js"
MARKER_START = "/* target-rule:start */"
MARKER_END = "/* target-rule:end */"

SCRIPT_PLUGIN = """
{body}
export {{ dbdTarget, dbdEndpoint }};
"""

COMPARE_SCRIPT = """
import {{ connectionTarget, connectionEndpoint }} from {module};
import {{ dbdTarget, dbdEndpoint }} from {plugin_copy};
const cases = {cases};
const endpoints = {endpoints};
const same = [];
for (const [label, kind, fields] of cases) {{
  const a = connectionTarget({{ kind, ...fields }});
  const b = dbdTarget({{ kind, ...fields }});
  if (a !== b) same.push(`target [${{label}}] module=${{a}} plugin=${{b}}`);
}}
for (const [label, kind, fields] of endpoints) {{
  const a = connectionEndpoint({{ kind, ...fields }});
  const b = dbdEndpoint({{ kind, ...fields }});
  if (a !== b) same.push(`endpoint [${{label}}] module=${{a}} plugin=${{b}}`);
}}
console.log(JSON.stringify(same));
"""


def node() -> str:
    found = shutil.which("node")
    if not found:
        raise unittest.SkipTest("node is not installed")
    return found


class ConnectionTargetTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        script = SCRIPT.format(
            module=json.dumps(MODULE.as_uri()),
            cases=json.dumps(CASES),
            endpoints=json.dumps(ENDPOINTS),
        )
        result = subprocess.run(
            [node(), "--input-type=module", "-e", script],
            capture_output=True,
            text=True,
            timeout=60,
        )
        if result.returncode != 0:
            raise AssertionError(f"node could not load the module:\n{result.stderr}")
        cls.answer = json.loads(result.stdout)

    def test_the_two_strings_that_were_wrong(self) -> None:
        """The exact text from the report must never come back."""
        targets = {label: got for label, got, _want in self.answer["target"]}
        duck = targets["a duckdb file is its path"]
        self.assertNotIn("://", duck, f"a file has no scheme: {duck!r}")
        self.assertFalse(duck.startswith(":"), f"a file has no empty host: {duck!r}")
        libsql = targets["a libsql endpoint is its url with the port"]
        self.assertFalse(libsql.endswith(":/"), f"nothing follows the colon: {libsql!r}")
        self.assertEqual(libsql.count(":"), 2, f"one scheme colon and one port colon: {libsql!r}")

    def test_every_target_reads_as_the_address(self) -> None:
        for label, got, want in self.answer["target"]:
            self.assertEqual(got, want, label)

    def test_the_header_line_names_a_user_only_where_there_is_one(self) -> None:
        for label, got, want in self.answer["endpoint"]:
            self.assertEqual(got, want, label)

    def test_the_copy_inside_plugin_js_agrees_with_the_module(self) -> None:
        """plugin.js cannot import the module, so its copy is compared against it on every case."""
        source = PLUGIN.read_text(encoding="utf-8")
        self.assertIn(MARKER_START, source, "the rule block must be marked so it can be checked")
        body = source[source.index(MARKER_START) + len(MARKER_START) : source.index(MARKER_END)]
        with tempfile.TemporaryDirectory() as folder:
            copy = Path(folder) / "plugin-rule.mjs"
            copy.write_text(SCRIPT_PLUGIN.format(body=body), encoding="utf-8")
            script = COMPARE_SCRIPT.format(
                module=json.dumps(MODULE.as_uri()),
                plugin_copy=json.dumps(copy.as_uri()),
                cases=json.dumps(CASES),
                endpoints=json.dumps(ENDPOINTS),
            )
            result = subprocess.run(
                [node(), "--input-type=module", "-e", script],
                capture_output=True,
                text=True,
                timeout=60,
            )
        self.assertEqual(result.returncode, 0, result.stderr)
        differences = json.loads(result.stdout)
        self.assertEqual(differences, [], "the plugin's copy drifted from ui/src/connection-target.js")


if __name__ == "__main__":
    unittest.main()
