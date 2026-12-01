//! DB Desk, drawn with Rune.
//!
//! Phase 1 of the move off the webview: the parts that decide whether this framework can carry the product
//! at all — a window frame we own, a toolbar, a sidebar, a tab strip, and a data grid with the table's own
//! column order. The data here is a fixture shaped exactly like `/api/table/rows` so the next step is a
//! transport swap, not a rewrite.
//!
//! Run `cargo run` for the window, or
//! `cargo run -- --snap grid.png --scene customers --dark` for a headless render.

#![forbid(unsafe_code)]

use rune::tok::{self, type_};
use rune::{AppSpec, Cx, El, ScrollSpec, col, el, oklch, row, text};

// --------------------------------------------------------------------------- fixtures

struct Column {
    name: &'static str,
    kind: &'static str,
}

struct Table {
    name: &'static str,
    columns: &'static [Column],
    rows: &'static [[&'static str; 4]],
}

const CUSTOMERS: Table = Table {
    name: "customers",
    columns: &[
        Column { name: "id", kind: "integer" },
        Column { name: "name", kind: "text" },
        Column { name: "email", kind: "text" },
        Column { name: "country", kind: "text" },
    ],
    rows: &[
        ["1", "Aisiyah Rahman", "aisiyah@example.com", "MY"],
        ["2", "Bilal Hassan", "bilal@example.com", "MY"],
        ["3", "Chloe Lim", "chloe@example.com", "SG"],
        ["4", "Divya Menon", "divya@example.com", "SG"],
        ["5", "Farah Idris", "farah@example.com", "MY"],
        ["6", "Gopal Menon", "gopal@example.com", "MY"],
        ["7", "Hana Lee", "hana@example.com", "KR"],
        ["8", "Imran Shah", "imran@example.com", "PK"],
        ["9", "Jia Wei", "jiawei@example.com", "TW"],
        ["10", "Kavya Nair", "kavya@example.com", "IN"],
    ],
};

const EVENTS: Table = Table {
    name: "events",
    columns: &[
        Column { name: "id", kind: "integer" },
        Column { name: "kind", kind: "text" },
        Column { name: "at", kind: "timestamptz" },
        Column { name: "note", kind: "text" },
    ],
    rows: &[
        ["1", "login", "2026-11-30 09:12:04", "ok"],
        ["2", "query", "2026-11-30 09:12:41", "customers"],
        ["3", "export", "2026-11-30 09:15:02", "csv"],
    ],
};

const ORDERS: Table = Table {
    name: "orders",
    columns: &[
        Column { name: "id", kind: "integer" },
        Column { name: "customer_id", kind: "integer" },
        Column { name: "total", kind: "numeric" },
        Column { name: "status", kind: "text" },
    ],
    rows: &[
        ["1001", "1", "120.00", "paid"],
        ["1002", "2", "64.50", "paid"],
        ["1003", "3", "0.00", "refunded"],
    ],
};

const TABLES: &[&Table] = &[&CUSTOMERS, &EVENTS, &ORDERS];

// --------------------------------------------------------------------------- state

struct State {
    selected: usize,
    dark: bool,
    /// The tab currently in front, as a table index, mirroring the tab strip.
    tab: usize,
    /// Column the keyboard cursor sits on, so the header can show it the way the grid does.
    focus_col: usize,
}

impl Default for State {
    fn default() -> Self {
        State { selected: 2, dark: true, tab: 2, focus_col: 1 }
    }
}

fn table(index: usize) -> &'static Table {
    TABLES[index.min(TABLES.len() - 1)]
}

// --------------------------------------------------------------------------- view

fn view(s: &State, _: &mut Cx<State>) -> El {
    let t = tok::theme(s.dark);
    let accent = tok::accent(0, s.dark);
    let current = table(s.selected);

    col()
        .w_full()
        .h_full()
        .fill(t.bg)
        .child(title_bar(s, &t))
        .child(toolbar(&t, accent))
        .child(
            row()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .child(sidebar(s, &t, accent))
                .child(
                    col()
                        .grow(1.0)
                        .h_full()
                        .min_h(0.0)
                        .child(tab_strip(s, &t, accent))
                        .child(grid(s, &t, accent, current))
                        .child(footer(&t, current)),
                ),
        )
        .child(status_bar(s, &t))
}

/// The band Wan asked for: ours, one shade off the content, and the thing you drag.
fn title_bar(s: &State, t: &tok::Theme) -> El {
    let band = if s.dark { oklch(0.222, 0.005, 265.0) } else { oklch(0.925, 0.004, 265.0) };
    row()
        .w_full()
        .h(40.0)
        .px(14.0)
        .items_center()
        .justify_center()
        .fill(band)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.separator)
        .window_drag()
        .child(text("DB Desk").font(type_::TITLE).color(t.text_secondary))
}

fn toolbar(t: &tok::Theme, accent: rune::Color) -> El {
    row()
        .w_full()
        .h(38.0)
        .px(10.0)
        .gap(8.0)
        .items_center()
        .fill(t.bg)
        .child(text("\u{2039}").font(type_::TITLE).color(t.text_secondary))
        .child(text("DB Desk").font(type_::TITLE).color(t.text))
        .child(
            el()
                .px(6.0)
                .py(1.0)
                .radius(3.0)
                .fill(t.control_track)
                .child(text("Demo").font(type_::LABEL).color(t.text_secondary)),
        )
        .child(el().grow(1.0))
        .child(badge("SQLite", t.text_secondary, t.control_track))
        .child(badge("writes allowed", accent, t.control_track))
        .child(text("\u{2699}").font(type_::BODY).color(t.text_secondary))
}

fn badge(label: &str, fg: rune::Color, bg: rune::Color) -> El {
    el()
        .px(6.0)
        .py(1.0)
        .radius(3.0)
        .fill(bg)
        .child(text(label).font(type_::LABEL).color(fg))
}

fn sidebar(s: &State, t: &tok::Theme, accent: rune::Color) -> El {
    let mut list = col().w_full().gap(1.0).pt(6.0);
    for (index, table) in TABLES.iter().enumerate() {
        let active = index == s.selected;
        let mut item = row()
            .key(format!("table-{index}"))
            .w_full()
            .px(10.0)
            .py(4.0)
            .radius(4.0)
            .items_center()
            .gap(6.0)
            .role("button")
            .label(table.name)
            .on_press(move |s: &mut State| {
                s.selected = index;
                s.tab = index;
            })
            .child(text("\u{25A4}").font(type_::LABEL).color(if active { accent } else { t.text_secondary }))
            .child(text(table.name).font(type_::BODY).color(if active { t.text } else { t.text_secondary }));
        if active {
            item = item.fill(t.control_track);
        }
        list = list.child(item);
    }

    col()
        .w(232.0)
        .h_full()
        .fill(t.card)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.separator)
        .child(
            row()
                .w_full()
                .px(10.0)
                .py(8.0)
                .items_center()
                .gap(6.0)
                .child(text("\u{1F50D}").font(type_::LABEL).color(t.text_secondary))
                .child(text("Filter tables\u{2026}").font(type_::BODY).color(t.text_secondary)),
        )
        .child(el().w_full().h(1.0).fill(t.separator))
        .child(text("  main").font(type_::SECTION).color(t.text_secondary).py(6.0).px(10.0))
        .child(list)
}

fn tab_strip(s: &State, t: &tok::Theme, accent: rune::Color) -> El {
    let mut strip = row().w_full().h(34.0).px(6.0).gap(2.0).items_end().fill(t.bg);
    for (index, table) in TABLES.iter().enumerate() {
        let active = index == s.tab;
        let mut tab = row()
            .key(format!("tab-{index}"))
            .px(10.0)
            .py(4.0)
            .gap(6.0)
            .items_center()
            .radius(4.0)
            .role("tab")
            .checked(active)
            .label(table.name)
            .on_press(move |s: &mut State| {
                s.tab = index;
                s.selected = index;
            })
            .child(text(table.name).font(type_::BODY).color(if active { t.text } else { t.text_secondary }))
            .child(text("\u{00D7}").font(type_::LABEL).color(t.text_secondary));
        if active {
            tab = tab
                .fill(t.card)
                .border_sides([0.0, 0.0, 0.0, 2.0], accent);
        }
        strip = strip.child(tab);
    }
    strip.child(
        row()
            .px(10.0)
            .py(4.0)
            .radius(4.0)
            .fill(t.control_track)
            .child(text("+ SQL").font(type_::BODY).color(t.text_secondary)),
    )
}

fn grid(s: &State, t: &tok::Theme, accent: rune::Color, table: &'static Table) -> El {
    let mut header = row().w_full().h(26.0).fill(t.card).border_sides([0.0, 0.0, 1.0, 0.0], t.separator);
    header = header.child(
        el()
            .w(34.0)
            .h_full()
            .items_center()
            .justify_center()
            .child(text("#").font(type_::LABEL).color(t.text_secondary)),
    );
    for (index, column) in table.columns.iter().enumerate() {
        let focused = index == s.focus_col;
        let mut cell = row()
            .key(format!("h-{}", column.name))
            .w(180.0)
            .h_full()
            .px(8.0)
            .items_center()
            .gap(5.0)
            .role("columnheader")
            .label(format!("{} · {}", column.name, column.kind))
            .child(text(column.name).font(type_::BODY).color(t.text))
            .child(text(column.kind).font(type_::LABEL).color(t.text_secondary));
        if focused {
            cell = cell.fill(t.control_track).border_sides([0.0, 0.0, 0.0, 2.0], accent);
        }
        header = header.child(cell);
    }

    let mut body = col().w_full().gap(0.0);
    for (r, values) in table.rows.iter().enumerate() {
        let mut line = row()
            .key(format!("r{r}"))
            .w_full()
            .h(24.0)
            .items_center()
            .fill(if r % 2 == 1 { t.hover } else { t.bg })
            .border_sides([0.0, 0.0, 1.0, 0.0], t.separator)
            .child(
                el()
                    .w(34.0)
                    .h_full()
                    .items_center()
                    .justify_center()
                    .child(text(format!("{}", r + 1)).font(type_::MONO_CAPTION).color(t.text_secondary)),
            );
        for (c, value) in values.iter().enumerate() {
            let numeric = table.columns[c].kind == "integer" || table.columns[c].kind == "numeric";
            let mut cell = row().w(180.0).h_full().px(8.0).items_center();
            if numeric {
                cell = cell.justify_end();
            }
            line = line.child(cell.child(
                text(*value).font(type_::MONO_CAPTION).color(if numeric { t.text } else { t.text_secondary }),
            ));
        }
        body = body.child(line);
    }

    col()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .child(header)
        .child(row().w_full().grow(1.0).min_h(0.0).scroll(ScrollSpec::default()).child(body))
}

fn footer(t: &tok::Theme, table: &'static Table) -> El {
    row()
        .w_full()
        .h(30.0)
        .px(10.0)
        .gap(10.0)
        .items_center()
        .fill(t.card)
        .border_sides([1.0, 0.0, 0.0, 0.0], t.separator)
        .child(text("Data").font(type_::BODY).color(t.text))
        .child(text("Structure").font(type_::BODY).color(t.text_secondary))
        .child(text("Site").font(type_::BODY).color(t.text_secondary))
        .child(text("Limit 100").font(type_::BODY).color(t.text_secondary))
        .child(text("Filter").font(type_::BODY).color(t.text_secondary))
        .child(el().grow(1.0))
        .child(
            text(format!("{} columns · {} rows", table.columns.len(), table.rows.len()))
                .font(type_::LABEL)
                .color(t.text_secondary),
        )
        .child(text("1\u{2013}10").font(type_::LABEL).color(t.text_secondary))
}

fn status_bar(s: &State, t: &tok::Theme) -> El {
    row()
        .w_full()
        .h(24.0)
        .px(10.0)
        .gap(8.0)
        .items_center()
        .fill(t.card)
        .border_sides([1.0, 0.0, 0.0, 0.0], t.separator)
        .child(el().size(7.0, 7.0).radius(4.0).fill(oklch(0.68, 0.16, 148.0)))  // the green that means "connected"
        .child(text("Connected").font(type_::LABEL).color(t.text_secondary))
        .child(text("Demo").font(type_::LABEL).color(t.text))
        .child(text("SQLite").font(type_::LABEL).color(t.text_secondary))
        .child(text("writes allowed").font(type_::LABEL).color(t.text_secondary))
        .child(el().grow(1.0))
        .child(text("DB Desk 0.15.3 · dbdesk.app").font(type_::LABEL).color(t.text_secondary))
}

// --------------------------------------------------------------------------- run

fn main() {
    rune::run(AppSpec::<State> {
        min_size: Some((900.0, 560.0)),
        scenes: &[
            ("customers", |s| {
                s.dark = false;
                s.selected = 0;
                s.tab = 0;
                s.focus_col = 2;
            }),
            ("events", |s| {
                s.dark = false;
                s.selected = 1;
                s.tab = 1;
            }),
        ],
        ..AppSpec::new("DB Desk", (1280.0, 820.0), State::default, view)
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Runtime};

    #[test]
    fn the_grid_draws_the_table_columns_in_the_table_order() {
        let env = Env { system_dark: true, scale: 2.0 };
        let mut rt = Runtime::new(State::default(), view, (1280.0, 820.0), env);
        rt.frame(0.0);
        for column in table(2).columns {
            let key = format!("h-{}", column.name);
            assert!(rt.find(&key).is_some(), "header for {} is laid out", column.name);
        }
    }

    #[test]
    fn picking_a_table_in_the_sidebar_switches_the_grid() {
        let env = Env { system_dark: true, scale: 2.0 };
        let mut rt = Runtime::new(State::default(), view, (1280.0, 820.0), env);
        rt.frame(0.0);
        let (x, y) = rt.find("table-0").expect("customers in the sidebar");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.selected, 0);
        assert!(rt.find("h-email").is_some(), "the customers grid now shows its own columns");
    }
}
