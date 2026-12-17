"""The window and the Rust store must agree on what a connection carries.

`emptyDraft()` is the window's contract for the edit form. If it grows a field the Rust `Connection` does not
know, saving the form silently drops it — which is how the custom tunnel settings, ClickHouse headers and HTTP
headers each disappeared in turn. This test fails on the next such drift instead of waiting for a user to
notice.
"""

from __future__ import annotations

import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
UI = ROOT / "ui" / "src" / "plugin.js"
STORE = ROOT / "src-sidecar" / "src" / "store.rs"

# The form carries these to decide how to draw the header box; they are not stored connection fields.
TRANSIENT = {
    "ch_headers_set",
    "ch_headers_clear",
    "ssh_password_set",
    "ssh_key_passphrase_set",
}


def draft_fields() -> set[str]:
    text = UI.read_text(encoding="utf-8")
    match = re.search(r"function emptyDraft\(\) \{\s*return \{(.*?)\n  \}\n\}", text, re.S)
    if not match:
        raise AssertionError("emptyDraft() was not found in ui/src/plugin.js")
    return set(re.findall(r"^\s*([A-Za-z_][A-Za-z0-9_]*):", match.group(1), re.M))


def rust_fields() -> set[str]:
    text = STORE.read_text(encoding="utf-8")
    match = re.search(r"pub struct Connection \{(.*?)\n\}", text, re.S)
    if not match:
        raise AssertionError("pub struct Connection was not found in store.rs")
    return set(re.findall(r"pub ([A-Za-z_][A-Za-z0-9_]*):", match.group(1)))


class ConnectionFieldContractTest(unittest.TestCase):
    def test_every_draft_field_has_a_rust_field(self) -> None:
        missing = sorted(draft_fields() - rust_fields() - TRANSIENT)
        self.assertEqual(
            missing,
            [],
            "these edit-form fields have no Rust Connection field, so saving would drop them: "
            f"{missing}",
        )

    def test_the_parser_finds_the_fields_it_is_guarding(self) -> None:
        # A regex that silently matched nothing would make the test above pass for the wrong reason.
        fields = draft_fields()
        for required in ("tunnel_command", "tunnel_env", "ch_headers", "http_headers", "ai_schema"):
            self.assertIn(required, fields)
        rust = rust_fields()
        for required in ("tunnel_command", "tunnel_env", "ch_headers_enc", "http_headers", "ai_schema"):
            self.assertIn(required, rust)


if __name__ == "__main__":
    unittest.main()
