//! DB Desk, drawn with Rune — phase 2: the real sidecar, and a grid that can hold 200k rows.
//!
//! Phase 1 proved the frame and the grid geometry with fixtures. This one talks to the Python sidecar the
//! shipped app already uses (`/api/connections`, `/api/connections/{id}/tree`, `/api/table/rows`) and draws
//! whatever comes back, with the row list virtualized so only the mounted window is built.
//!
//! Point it at a running sidecar:
//!
//! ```sh
//! DBDESK_PORT=8946 cargo run
//! DBDESK_PORT=8946 cargo run -- --snap shot.png      # headless render of live data
//! ```

#![forbid(unsafe_code)]

mod api;

use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};

use rune::tok::{self, type_};
use rune::{AppSpec, Cx, El, GrowthSpec, ScrollSpec, Waker, col, el, oklch, row, text};
use serde_json::Value;

use api::{Client, Connection, RowPage, RowRequest, TableRef, cell_text, is_numeric};

const ROW_HEIGHT: f32 = 24.0;
const PAGE_LIMIT: u32 = 500;

// --------------------------------------------------------------------------- messages from the workers

enum Msg {
    Ready { connection: Connection, tables: Vec<TableRef> },
    Page { index: usize, page: RowPage },
    Failed(String),
}

type Inbox = Arc<Mutex<Option<Receiver<Msg>>>>;

struct State {
    port: u16,
    loading: bool,
    error: String,
    connection: Option<Connection>,
    tables: Vec<TableRef>,
    selected: usize,
    page: Option<RowPage>,
    dark: bool,
    inbox: Inbox,
    waker: Waker,
}

impl Default for State {
    fn default() -> Self {
        State {
            port: std::env::var("DBDESK_PORT").ok().and_then(|v| v.parse().ok()).unwrap_or(8946),
            loading: true,
            error: String::new(),
            connection: None,
            tables: Vec::new(),
            selected: 0,
            page: None,
            dark: true,
            inbox: Arc::new(Mutex::new(None)),
            waker: Arc::new(|| {}),
        }
    }
}

fn spawn<F>(state: &mut State, job: F)
where
    F: FnOnce(Client) -> Vec<Msg> + Send + 'static,
{
    let client = Client::new(state.port);
    let (tx, rx) = channel();
    if let Ok(mut slot) = state.inbox.lock() {
        *slot = Some(rx);
    }
    let wake = Arc::clone(&state.waker);
    std::thread::spawn(move || {
        for message in job(client) {
            if tx.send(message).is_err() {
                break;
            }
            wake();
        }
    });
}

fn load_everything(client: Client) -> Vec<Msg> {
    // the sidecar may still be binding its port when the window appears
    for _ in 0..40 {
        if client.health().is_ok() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(150));
    }
    let connections = match client.connections() {
        Ok(list) => list,
        Err(error) => return vec![Msg::Failed(error)],
    };
    let Some(connection) = connections.into_iter().next() else {
        return vec![Msg::Failed("no connections yet — add one in the launcher".into())];
    };
    let database = database_of(&connection);
    let tables = match client.tree(&connection.id, &database) {
        Ok(tables) => tables,
        Err(error) => return vec![Msg::Failed(error)],
    };
    let mut messages = vec![Msg::Ready { connection: connection.clone(), tables: tables.clone() }];
    if let Some(first) = tables.first() {
        match client.rows(&request_for(&connection, &database, first)) {
            Ok(page) => messages.push(Msg::Page { index: 0, page }),
            Err(error) => messages.push(Msg::Failed(error)),
        }
    }
    messages
}

fn database_of(connection: &Connection) -> String {
    if connection.database.is_empty() {
        connection.dbname.clone()
    } else {
        connection.database.clone()
    }
}

fn request_for(connection: &Connection, database: &str, table: &TableRef) -> RowRequest {
    RowRequest {
        connection: connection.id.clone(),
        database: database.to_string(),
        schema: table.schema.clone(),
        table: table.name.clone(),
        limit: PAGE_LIMIT,
        offset: 0,
    }
}

fn setup(state: &mut State, wake: Waker) {
    state.waker = Arc::clone(&wake);
    spawn(state, load_everything);
}

fn poll(state: &mut State, _seconds: f64, _tx: &mut rune::Tx) -> bool {
    let messages: Vec<Msg> = {
        let guard = match state.inbox.lock() {
            Ok(guard) => guard,
            Err(_) => return false,
        };
        match guard.as_ref() {
            Some(rx) => rx.try_iter().collect(),
            None => return false,
        }
    };
    if messages.is_empty() {
        return false;
    }
    for message in messages {
        match message {
            Msg::Ready { connection, tables } => {
                state.connection = Some(connection);
                state.tables = tables;
                state.error.clear();
            }
            Msg::Page { index, page } => {
                state.selected = index;
                state.page = Some(page);
                state.loading = false;
                state.error.clear();
            }
            Msg::Failed(error) => {
                state.error = error;
                state.loading = false;
            }
        }
    }
    true
}

// --------------------------------------------------------------------------- view

fn view(s: &State, _: &mut Cx<State>) -> El {
    let t = tok::theme(s.dark);
    let accent = tok::accent(0, s.dark);
    col()
        .w_full()
        .h_full()
        .fill(t.bg)
        .child(title_bar(&t))
        .child(toolbar(s, &t, accent))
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
                        .child(match (&s.page, s.loading, s.error.is_empty()) {
                            (_, true, _) => centred("Loading rows…", &t),
                            (_, _, false) => centred(&s.error, &t),
                            (Some(page), _, _) => grid(&t, accent, page),
                            (None, _, _) => centred("Pick a table from the list", &t),
                        })
                        .child(footer(s, &t)),
                ),
        )
        .child(status_bar(&t, s))
}

fn centred(message: &str, t: &tok::Theme) -> El {
    col()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .items_center()
        .justify_center()
        .child(text(message.to_string()).font(type_::BODY).color(t.text_secondary))
}

fn title_bar(t: &tok::Theme) -> El {
    let band = if t.bg == tok::theme(true).bg {
        oklch(0.222, 0.005, 265.0)
    } else {
        oklch(0.925, 0.004, 265.0)
    };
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

fn toolbar(s: &State, t: &tok::Theme, accent: rune::Color) -> El {
    let name = s.connection.as_ref().map(|c| c.name.clone()).unwrap_or_else(|| "DB Desk".into());
    let kind = s.connection.as_ref().map(|c| c.kind.clone()).unwrap_or_default();
    let readonly = s.connection.as_ref().map(|c| c.readonly).unwrap_or(true);
    let mut bar = row()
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
                .child(text(name).font(type_::LABEL).color(t.text_secondary)),
        )
        .child(el().grow(1.0));
    if !kind.is_empty() {
        bar = bar.child(badge(&kind, t.text_secondary, t.control_track));
        bar = bar.child(badge(
            if readonly { "read-only" } else { "writes allowed" },
            if readonly { t.text_secondary } else { accent },
            t.control_track,
        ));
    }
    bar.child(text("\u{2699}").font(type_::BODY).color(t.text_secondary))
}

fn badge(label: &str, fg: rune::Color, bg: rune::Color) -> El {
    el()
        .px(6.0)
        .py(1.0)
        .radius(3.0)
        .fill(bg)
        .child(text(label.to_string()).font(type_::LABEL).color(fg))
}

fn sidebar(s: &State, t: &tok::Theme, accent: rune::Color) -> El {
    let mut list = col().w_full().gap(1.0).pt(6.0);
    for (index, table) in s.tables.iter().enumerate() {
        let active = index == s.selected;
        let name = table.name.clone();
        let schema = table.schema.clone();
        let mut item = row()
            .key(format!("table-{index}"))
            .w_full()
            .px(10.0)
            .py(4.0)
            .radius(4.0)
            .items_center()
            .gap(6.0)
            .role("button")
            .label(format!("{}.{}", table.schema, table.name))
            .on_press(move |s: &mut State| {
                if let Some(connection) = s.connection.clone() {
                    let database = database_of(&connection);
                    let table = TableRef {
                        schema: schema.clone(),
                        name: name.clone(),
                        kind: "table".into(),
                        est_rows: 0,
                    };
                    let request = request_for(&connection, &database, &table);
                    let index = s.tables.iter().position(|t| t.name == table.name).unwrap_or(0);
                    s.loading = true;
                    spawn(s, move |client| match client.rows(&request) {
                        Ok(page) => vec![Msg::Page { index, page }],
                        Err(error) => vec![Msg::Failed(error)],
                    });
                }
            })
            .child(text("\u{25A4}").font(type_::LABEL).color(if active { accent } else { t.text_secondary }))
            .child(
                text(table.name.clone())
                    .font(type_::BODY)
                    .color(if active { t.text } else { t.text_secondary }),
            )
            .child(el().grow(1.0));
        if table.est_rows > 0 {
            item = item.child(
                text(format!("{}", table.est_rows))
                    .font(type_::LABEL)
                    .color(t.text_secondary),
            );
        }
        if active {
            item = item.fill(t.control_track);
        }
        list = list.child(item);
    }

    col()
        .w(240.0)
        .h_full()
        .fill(t.card)
        .border_sides([0.0, 0.0, 0.0, 1.0], t.separator)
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
        .child(
            row()
                .w_full()
                .px(10.0)
                .py(6.0)
                .child(text("main").font(type_::SECTION).color(t.text_secondary))
                .child(el().grow(1.0))
                .child(
                    text(format!("{}", s.tables.len()))
                        .font(type_::LABEL)
                        .color(t.text_secondary),
                ),
        )
        .child(
            row()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec::default())
                .child(list),
        )
}

fn tab_strip(s: &State, t: &tok::Theme, accent: rune::Color) -> El {
    let label = s
        .tables
        .get(s.selected)
        .map(|table| table.name.clone())
        .unwrap_or_else(|| "—".into());
    row()
        .w_full()
        .h(34.0)
        .px(6.0)
        .gap(2.0)
        .items_end()
        .fill(t.bg)
        .child(
            row()
                .key("tab-active")
                .px(10.0)
                .py(4.0)
                .gap(6.0)
                .items_center()
                .radius(4.0)
                .role("tab")
                .checked(true)
                .label(label.clone())
                .fill(t.card)
                .border_sides([0.0, 0.0, 0.0, 2.0], accent)
                .child(text(label).font(type_::BODY).color(t.text))
                .child(text("\u{00D7}").font(type_::LABEL).color(t.text_secondary)),
        )
        .child(
            row()
                .px(10.0)
                .py(4.0)
                .radius(4.0)
                .fill(t.control_track)
                .child(text("+ SQL").font(type_::BODY).color(t.text_secondary)),
        )
}

fn grid(t: &tok::Theme, accent: rune::Color, page: &RowPage) -> El {
    let mut header = row()
        .w_full()
        .h(26.0)
        .fill(t.card)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.separator)
        .child(
            el()
                .w(46.0)
                .h_full()
                .items_center()
                .justify_center()
                .child(text("#").font(type_::LABEL).color(t.text_secondary)),
        );
    for (index, column) in page.columns.iter().enumerate() {
        let mut cell = row()
            .key(format!("h-{index}"))
            .w(180.0)
            .h_full()
            .px(8.0)
            .items_center()
            .gap(5.0)
            .role("columnheader")
            .label(format!("{} · {}", column.name, column.kind))
            .child(text(column.name.clone()).font(type_::BODY).color(t.text))
            .child(text(column.kind.clone()).font(type_::LABEL).color(t.text_secondary));
        if index == 0 {
            cell = cell.fill(t.control_track).border_sides([0.0, 0.0, 0.0, 2.0], accent);
        }
        header = header.child(cell);
    }

    // Only the mounted window is built: 200k rows cost the rows on screen, not 200k elements.
    let rows = row()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec::default())
        .child(
            col()
                .key("rows")
                .w_full()
                .growth(GrowthSpec::default())
                .virtual_rows(
                    page.rows.len(),
                    ROW_HEIGHT,
                    |_s: &State, i| std::borrow::Cow::Owned(format!("row-{i}")),
                    |s: &State, i| {
                        // a virtual row builder is 'static, so it takes the theme from the state it is given
                        let theme = tok::theme(s.dark);
                        let t = &theme;
                        let Some(page) = s.page.as_ref() else {
                            return row().h(ROW_HEIGHT);
                        };
                        let values = page.rows.get(i).map(Vec::as_slice).unwrap_or(&[]);
                        let mut line = row()
                            .w_full()
                            .h(ROW_HEIGHT)
                            .items_center()
                            .fill(if i % 2 == 1 { t.hover } else { t.bg })
                            .border_sides([0.0, 0.0, 1.0, 0.0], t.separator)
                            .child(
                                el()
                                    .w(46.0)
                                    .h_full()
                                    .items_center()
                                    .justify_center()
                                    .child(
                                        text(format!("{}", i + 1))
                                            .font(type_::MONO_CAPTION)
                                            .color(t.text_secondary),
                                    ),
                            );
                        for (c, _column) in page.columns.iter().enumerate() {
                            let value = values.get(c).cloned().unwrap_or(Value::Null);
                            let numeric = is_numeric(&value);
                            let mut cell = row().w(180.0).h_full().px(8.0).items_center();
                            if numeric {
                                cell = cell.justify_end();
                            }
                            line = line.child(cell.child(
                                text(cell_text(&value)).font(type_::MONO_CAPTION).color(if numeric {
                                    t.text
                                } else {
                                    t.text_secondary
                                }),
                            ));
                        }
                        line
                    },
                ),
        );

    col().w_full().grow(1.0).min_h(0.0).child(header).child(rows)
}

fn footer(s: &State, t: &tok::Theme) -> El {
    let (columns, rows, ms) = match &s.page {
        Some(page) => (page.columns.len(), page.rows.len(), page.duration_ms),
        None => (0, 0, 0),
    };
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
        .child(text(format!("Limit {PAGE_LIMIT}")).font(type_::BODY).color(t.text_secondary))
        .child(text("Filter").font(type_::BODY).color(t.text_secondary))
        .child(el().grow(1.0))
        .child(
            text(format!("{columns} columns · {rows} rows · {ms} ms"))
                .font(type_::LABEL)
                .color(t.text_secondary),
        )
}

fn status_bar(t: &tok::Theme, s: &State) -> El {
    let (state_label, colour) = if s.error.is_empty() {
        ("Connected", oklch(0.68, 0.16, 148.0))
    } else {
        ("Error", oklch(0.62, 0.19, 25.0))
    };
    let mut bar = row()
        .w_full()
        .h(24.0)
        .px(10.0)
        .gap(8.0)
        .items_center()
        .fill(t.card)
        .border_sides([1.0, 0.0, 0.0, 0.0], t.separator)
        .child(el().size(7.0, 7.0).radius(4.0).fill(colour))
        .child(text(state_label).font(type_::LABEL).color(t.text_secondary));
    if let Some(connection) = &s.connection {
        bar = bar
            .child(text(connection.name.clone()).font(type_::LABEL).color(t.text))
            .child(text(connection.kind.clone()).font(type_::LABEL).color(t.text_secondary));
        if connection.readonly {
            bar = bar.child(text("read-only").font(type_::LABEL).color(t.text_secondary));
        }
    }
    bar.child(el().grow(1.0))
        .child(text("DB Desk 0.15.4 · Rune").font(type_::LABEL).color(t.text_secondary))
}

/// Measure the one part both apps pay for: the round trip to the sidecar, and the work of turning its JSON into the
/// cells a row needs. Run it with a sidecar up:
///
/// ```sh
/// DBDESK_PORT=8946 cargo run -- --bench-pages 40
/// ```
fn bench_pages(passes: usize) -> ! {
    let port: u16 = std::env::var("DBDESK_PORT").ok().and_then(|value| value.parse().ok()).unwrap_or(8946);
    let client = Client::new(port);
    let connection = match client.connections().and_then(|list| list.into_iter().next().ok_or("no connections".to_string())) {
        Ok(connection) => connection,
        Err(error) => {
            eprintln!("bench: {error}");
            std::process::exit(1);
        }
    };
    let table = match client
        .tree(&connection.id, &database_of(&connection))
        .and_then(|tables| tables.into_iter().next().ok_or("no tables".to_string()))
    {
        Ok(table) => table,
        Err(error) => {
            eprintln!("bench: {error}");
            std::process::exit(1);
        }
    };
    let request = request_for(&connection, &database_of(&connection), &table);
    let mut samples: Vec<f64> = Vec::with_capacity(passes);
    let mut cells = 0usize;
    for _ in 0..passes {
        let started = std::time::Instant::now();
        match client.rows(&request) {
            Ok(page) => {
                // the work the grid does per row, so the number includes it
                for row in &page.rows {
                    for value in row {
                        cells += cell_text(value).len();
                    }
                }
                samples.push(started.elapsed().as_secs_f64() * 1000.0);
            }
            Err(error) => {
                eprintln!("bench: {error}");
                std::process::exit(1);
            }
        }
    }
    samples.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let at = |q: f64| samples[((samples.len() as f64 - 1.0) * q).round() as usize];
    println!(
        "bench: {} pages of table {} — p50 {:.1} ms, p95 {:.1} ms, max {:.1} ms, {} cells touched",
        samples.len(),
        table.name,
        at(0.5),
        at(0.95),
        samples[samples.len() - 1],
        cells
    );
    std::process::exit(0);
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if let Some(index) = args.iter().position(|arg| arg == "--bench-pages") {
        let passes = args.get(index + 1).and_then(|value| value.parse().ok()).unwrap_or(20);
        bench_pages(passes);
    }
    rune::run(AppSpec::<State> {
        min_size: Some((900.0, 560.0)),
        setup: Some(setup),
        poll: Some(poll),
        ..AppSpec::new("DB Desk", (1280.0, 820.0), State::default, view)
    });
}
