"""Reading a value with the keyboard, not editing a whole row.

The grid could be walked with the arrow keys, but there was no way to get *inside* a cell: double-click
opened the editor (writable tables only), Enter did nothing, and Ctrl+C always copied the entire cell.
So copying one fragment of a long value meant copying everything and cutting it up elsewhere.

These assertions cover the three pieces that make it work — Enter/F2 opens the cell, a read-only table
gets a viewer rather than an editor, and Ctrl+C yields to a real text selection.
"""

import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PLUGIN = (ROOT / "ui" / "src" / "plugin.js").read_text()


def between(start_marker: str, end_marker: str) -> str:
    start = PLUGIN.index(start_marker)
    return PLUGIN[start : PLUGIN.index(end_marker, start)]


class KeyboardCellTest(unittest.TestCase):
    def test_enter_and_f2_open_the_cell_under_the_cursor(self):
        body = between("  const onGridKeyDown = (event) => {", "  if (!columns || columns.length === 0) {")
        self.assertIn("event.key === 'Enter' || event.key === 'F2'", body)
        self.assertIn("onOpenCell(", body)

    def test_copy_yields_to_a_selection(self):
        body = between("  const onGridKeyDown = (event) => {", "  if (!columns || columns.length === 0) {")
        self.assertIn("window.getSelection()", body)
        # the selection must be checked *before* the whole-cell copy
        self.assertLess(body.index("window.getSelection()"), body.index("cell.innerText"))

    def test_a_read_only_table_gets_a_viewer_not_an_editor(self):
        body = between("  const openCell = (rowIndex, columnIndex, value, rect, hint) => {", "  const previewMutation")
        self.assertIn("const writable = Boolean(active && !active.readonly", body)
        self.assertIn("editCell(rowIndex, columnIndex, value, rect)", body)
        self.assertIn("readOnly: true", body)

    def test_the_viewer_is_a_real_text_field_with_a_caret(self):
        body = between("  if (readOnly) {", "  if (kind === 'json') {")
        self.assertIn("autoFocus: true", body)
        self.assertIn("textarea", body)
        self.assertIn("data-dbdesk-editor': 'readonly'", body)

    def test_the_viewer_says_how_to_copy_and_closes_on_escape(self):
        body = between("  if (readOnly) {", "  if (kind === 'json') {")
        self.assertIn("Ctrl+C copies the selection", body)
        self.assertIn("event.key === 'Escape'", body)
        self.assertIn("onCancel()", body)

    def test_the_copy_button_prefers_the_selection(self):
        body = between("    const copySelection = async () => {", "    return jsxs('div', {")
        self.assertIn("selectionStart", body)
        self.assertIn("selectionEnd", body)
        self.assertIn("field.value.slice(start, end)", body)

    def test_cell_text_can_be_selected_in_place(self):
        """Dragging inside a cell should select characters, without opening the editor."""
        self.assertIn(".dbd-app td[data-cell] { user-select: text; }", PLUGIN)
        self.assertIn(".dbd-app td[data-cell] .dbd-cell-inner { cursor: text; }", PLUGIN)

    def test_a_text_drag_does_not_move_the_cell_cursor(self):
        body = between("onClick: onSelectCell", "onTouchStart")
        self.assertIn("window.getSelection()", body)
        self.assertIn("if (picked) return", body)

    def test_a_drag_that_hits_the_edge_hands_over_to_the_viewer(self):
        """A truncated cell has nowhere to drag to; the rest of the value lives in the viewer."""
        body = between("onMouseUp: (event) => {", "onTouchStart: onLongPress")
        self.assertIn("atEdge", body)
        self.assertIn("cutOff", body)
        self.assertIn("onOpenCell(ri, ci, value, box, { selectTo: picked.length })", body)
        # the CSS ellipsis makes scrollWidth useless here; the text itself is measured
        self.assertIn("createRange()", body)
        self.assertIn("selectNodeContents(span)", body)

    def test_the_viewer_keeps_what_was_already_selected(self):
        body = between("if (!readOnly || !editor.selectTo) return", "  const top = Math.max")
        self.assertIn("setSelectionRange(", body)
        self.assertIn("field.focus()", body)

    def test_double_click_also_works_when_the_table_takes_no_writes(self):
        body = between("onDoubleClick:", "children:\n                              fkMap")
        self.assertIn("onOpenCell || editable", body)


if __name__ == "__main__":
    unittest.main()
