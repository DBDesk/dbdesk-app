"""Column order is a view: it must move, it must stay moved, and it must not need a mouse.

Wan asked for Excel's gesture — drag a column header left or right. Three things make that real rather
than decorative, and each has broken a neighbouring feature in this codebase before: the grid has to
draw the ordered list (not the server's), the order has to be part of the saved view state (the first
attempt moved columns and forgot them on reload because the persistence effect did not list it), and
the resize handle must keep resizing instead of starting a drag.
"""

import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PLUGIN = (ROOT / "ui" / "src" / "plugin.js").read_text(encoding="utf-8")


def block(start, length=2400):
    at = PLUGIN.index(start)
    return PLUGIN[at : at + length]


class HeaderDragTest(unittest.TestCase):
    def test_header_is_draggable_only_when_reordering_is_offered(self):
        header = block("draggable: Boolean(onReorderColumn)", 3000)
        self.assertIn("draggable: Boolean(onReorderColumn)", header)

    def test_dragstart_carries_the_column_name_and_drop_reads_it(self):
        header = block("draggable: Boolean(onReorderColumn)", 3000)
        self.assertIn("event.dataTransfer.setData('text/plain', col.name)", header)
        self.assertIn("const from = event.dataTransfer.getData('text/plain') || draggingColumn", header)
        self.assertIn("onReorderColumn(from, col.name)", header)

    def test_drop_is_only_allowed_on_a_different_header(self):
        header = block("draggable: Boolean(onReorderColumn)", 3000)
        self.assertIn("const carrying = draggingColumn || (types.includes('text/plain') ? 'text/plain' : '')", header)
        self.assertIn("if (!carrying) return", header)
        self.assertIn("if (draggingColumn && draggingColumn === col.name) return", header)
        self.assertIn("event.preventDefault()", header)

    def test_resize_handle_cannot_start_a_drag(self):
        handle = block("key: 'resize'", 400)
        self.assertIn("draggable: false", handle)
        self.assertIn("onMouseDown: (event) => startColResize(event, col.name)", handle)

    def test_the_dragged_and_target_headers_show_where_it_will_land(self):
        header = block("draggable: Boolean(onReorderColumn)", 3000)
        self.assertIn("draggingColumn === col.name && 'opacity-40'", header)
        # the caret must survive a collapsed table, where a left border is swallowed
        self.assertIn("boxShadow: 'inset 2px 0 0 0 var(--primary, #3b82f6)'", header)


class ReorderMathTest(unittest.TestCase):
    def test_reorder_moves_from_to_and_leaves_the_source_array_alone(self):
        body = block("  const reorderColumn = (fromName, toName) => {", 900)
        self.assertIn("const next = [...names]", body, "the incoming array must not be mutated")
        self.assertIn("next.splice(from, 1)", body)
        self.assertIn("next.splice(to, 0, fromName)", body)
        self.assertIn("if (from < 0 || to < 0 || from === to) return", body)
        self.assertIn("setColumnOrder(next)", body)

    def test_unknown_columns_fall_to_the_end(self):
        helper = block("  const orderedColumns = (() => {", 1800)
        self.assertIn("const fallback = columnOrder.length + 1", helper)
        self.assertIn("rank.has(a.name) ? rank.get(a.name) : fallback", helper)


class OrderIsViewStateTest(unittest.TestCase):
    def test_grid_draws_the_ordered_columns(self):
        self.assertIn("columns: orderedColumns,", PLUGIN)
        self.assertNotIn("columns: data ? data.columns : null,", PLUGIN)

    def test_order_is_saved_and_restored_with_the_tab(self):
        self.assertIn("    columnOrder\n", PLUGIN, "currentViewState must carry the order")
        self.assertIn(
            "setColumnOrder(Array.isArray(state.columnOrder) ? state.columnOrder : [])", PLUGIN
        )

    def test_persistence_effect_reacts_to_the_order(self):
        """The measured failure: dragging worked, reload forgot, because this list was incomplete."""
        effect = block("  // Keep the store warm: tabs, the active one, and the view state behind it.", 700)
        self.assertIn("columnOrder]", effect)

    def test_a_table_with_no_saved_order_keeps_the_table_order(self):
        """Not the payload's order — the catalogue's: see tests/test_column_default_order.py."""
        helper = block("  const orderedColumns = (() => {", 1800)
        self.assertIn("if (!columnsMeta.length) return withIndex", helper)
        self.assertIn("const position = new Map(columnsMeta.map((column, index) => [column.name, index]))", helper)


class KeyboardTest(unittest.TestCase):
    def test_alt_arrow_moves_the_focused_header(self):
        helper = block("  const moveColumn = (name, delta) => {", 900)
        keys = block("onKeyDown: onReorderColumn", 500)
        self.assertIn("event.altKey", keys)
        self.assertIn("event.key === 'ArrowLeft' ? -1 : 1", keys)
        self.assertIn("onReorderColumn(name, visibleColumnNames[to])", helper)

    def test_focus_returns_to_the_moved_header(self):
        helper = block("  const moveColumn = (name, delta) => {", 900)
        self.assertIn('table thead th[data-col="${CSS.escape(name)}"]', helper)
        self.assertIn("moved.focus()", helper)

    def test_moving_skips_hidden_columns(self):
        helper = block("  const visibleColumnNames = (columns || [])", 400)
        self.assertIn(".filter((column) => !hiddenSet.has(column.name))", helper)

    def test_the_hint_names_the_gesture(self):
        self.assertRegex(PLUGIN, re.compile(r"drag to reorder, Alt\+←/→ to move"))


if __name__ == "__main__":
    unittest.main()
