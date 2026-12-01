# Changelog

## 0.8.27

- A JSON column is now read as JSON. Callback and API-log tables store a body whose quotes were escaped into
  the text (`{\"Success\":false,...}`), so the cell viewer showed one long line of backslashes that wrapped
  mid-token. It now opens indented with a `JSON` badge, a `Formatted / Raw` switch (Raw is exactly what the
  database stores) and a `Wrap` toggle that starts off for long single-line values.
- Copy still gives the stored value; `Copy shown` gives the indented text when you want to paste it into a
  bug report. The write path is untouched: nothing reformats a value you are about to save.
## 0.8.26

- An MCP or HTTP connection can now generate SQL, export SQL and use AI autocomplete — as long as it says
  which SQL dialect it speaks (it already had to, to quote anything). The gates asked "what kind of
  connection is this?" when the real question was "does it run SQL?". "SQL generation works on PostgreSQL,
  MySQL/MariaDB, ClickHouse and SQLite" went away with it.
- The generated SQL is quoted and filtered in the gateway's dialect: `"public"."t"` with ILIKE for a
  PostgreSQL gateway, backticks with LOWER(CAST(...)) for a MySQL one, positionCaseInsensitiveUTF8 for
  ClickHouse.
- Writes are unchanged: dropping tables and inserting rows still need a driver that can commit.
## 0.8.25

- A column header no longer claims "unknown type" when the answer is sitting in the column metadata. The
  gateway on an MCP connection sends bare column names with the rows, so every tooltip read "created_at ·
  type not reported"; the type now comes from the catalogue, and if it is genuinely unavailable the header
  says so instead of inventing "unknown".
- An MCP gateway that does report column types no longer has them dropped in transit.
## 0.8.24

- Columns now default to the table's own order — the catalogue's ordinal position, which is what the
  database itself says. The row payload is not a reliable source: a driver or gateway can hand its columns
  back in any order it likes (a JSON round-trip makes it alphabetical), and that silently relaid the grid.
- Reordering no longer moves values under the wrong header. The grid drew cells by walking the *row*, so a
  moved column paired a new header with somebody else's value; each column now carries where its value
  lives in the row.
- The header menu gained "Reset column order" for going back to the table's own order after dragging.
## 0.8.23

- Column headers can be dragged left and right, Excel-style: the dragged header dims, the one it will land
  on shows a caret, and the order sticks to the tab — switching tables, switching connections or
  restarting the app brings it back.
- The same move from the keyboard: focus a header and press Alt+← / Alt+→. Focus stays on the column you
  moved, so a column can be walked across the grid without touching the mouse. Also listed in the
  shortcut sheet.
- The resize handle is untouched — dragging it still resizes, and cannot start a reorder.
## 0.8.22

- Zoom, the last connection and the open tabs are remembered across restarts. They were kept in
  localStorage, which is scoped to an origin — and the packaged app is served from a sidecar on a *free*
  port, so every launch was a new origin with an empty store. One cause, three complaints.
- The query timeout is now a setting (Settings → Query timeout, 5–600 s, 0 = no limit) instead of a
  fixed 30 s. SQLite finally honours it too: it had no statement timeout at all before.
- The window's title bar and the updater pill stop lying about the version — it is injected from
  package.json at build time instead of being typed into `main.jsx` (they said 0.14.1 for two releases).

## 0.8.21

- A drag that runs into the right edge of a **truncated** cell opens the viewer and keeps what was
  already selected, so the rest of a long value is reachable with Shift+End instead of the drag simply
  stopping at the ellipsis. A drag that stays inside the cell still just selects text.
- Truncation is measured from the text itself: the CSS ellipsis leaves scrollWidth equal to
  clientWidth, so the box cannot tell you whether anything is cut off.

## 0.8.20

- Text inside a cell is selectable in place: drag across a value to highlight part of it and Ctrl+C
  copies exactly that. No editor needed, and a drag no longer moves the cell cursor — the user is
  picking characters, not navigating.
- The status line now says so: "Enter or double-click a cell to edit · drag to select text".

## 0.8.19

- **Enter** (or F2) on a focused cell now opens the cell itself, with a blinking caret, so part of a
  value can be selected and copied instead of taking the whole row. Works with the arrow keys alone:
  walk to the cell, press Enter, Shift+arrow or drag to pick the fragment, Ctrl+C, Esc.
- On a read-only connection the cell opens as a viewer rather than an editor: same text field, no Save,
  plus a Copy button that copies the selection if there is one and the whole value otherwise.
- Ctrl+C in the grid now yields to a text selection when one exists — previously it always copied the
  entire cell, ignoring what the user had highlighted.
- Double-click opens a read-only cell too; it used to do nothing at all when the table took no writes.

## 0.8.18

- The operator menu now depends on the column. An integer, a money column, a date or a boolean gets
  `= ≠ > < ≥ ≤ is null is not null` and no text matching — offering "contains" on an integer invites a
  filter that Postgres rejects outright and MySQL silently matches nothing. Text columns, and any type
  we do not recognise, keep every operator rather than quietly losing choices.
- Changing the column of a filter drops an operator the new column cannot answer, instead of leaving a
  "contains" attached to an integer.
- `timestamptz` / `timetz` are recognised as temporal — the old pattern matched `timestamp` only when a
  non-letter followed, so Postgres' shorthand slipped through.

## 0.8.17

- The filter menu now says which way each text comparison goes: **contains / starts with / ends with**,
  each in "(ignores case)" and "(match case)" form. A bare "contains" left the answer to the column's
  collation — case-insensitive on MySQL, case-sensitive on Postgres — so the same filter returned
  different rows on different servers.
- `ends with` was advertised to the SQL builder but never implemented; it silently behaved like `=`.
  It now works on every dialect (substr for SQLite, LIKE for Postgres/MySQL/SQL Server, endsWith for
  ClickHouse).

## 0.8.16

- **Stop** in the wait pill: after a second or so, a query or a table load can be stopped instead of
  waited out. The window abandons the request immediately and tells the server to end the work.
- A slow query no longer freezes the server. The routes were `async` but the engines are blocking, so
  one unindexed filter stopped everything — including the button that would have cancelled it. Engine
  calls now run in a worker thread, and `/api/cancel/{token}` answers in milliseconds while a query
  runs (measured: 25 ms during a 30M-row scan).
- What Stop can honestly promise: SQLite and the `psql`/`mysql` clients stop at once (measured: a
  cancelled SQLite query returned HTTP 499 "cancelled" in 2.07 s instead of running to completion);
  the pure-Python drivers close their socket, which ends the wait and drops the pooled connection so
  the next query reconnects cleanly.

## 0.8.15

- Tabs belong to a database, not to the window. Open a table in one connection, switch to another and
  come back — the tab is still there, with its filters, sort and page, and the grid reopens on it.
  The same holds for databases inside one connection, and the workspace survives closing the app
  (the list is kept in localStorage; query results are not, they are re-run).
- Dropping a table now closes only that table's tabs instead of every tab in the window.

## 0.8.14

- A wait now looks like a wait. Loading rows, running a query and loading a schema all show the same
  small pill with a spinner and a word saying which one is happening — before this, a heavy filter or
  a cold page changed nothing on screen, so the window looked asleep.
- Fixed a race behind that: two loads in flight (a table click while a page was still coming back)
  could clear the "loading" state early, and a slow first response could overwrite the newer rows.
  The newest request now wins, for results, errors and the flag.

## 0.8.13

- Keyboard navigation in the tree and the data grid: one tab stop per pane, arrow keys to move,
  Home/End for the ends of a row, PageUp/PageDown, and Ctrl+C to copy the focused cell. Opening a
  database or a table no longer needs the mouse.
- Settings and the shortcut sheet are real dialogs: focus moves in, Tab stays inside, Escape closes
  and focus returns to the control that opened them.
- A page of rows can now be 1000 or 2000 rows (the grid virtualises above 100), so the page-size
  picker offers both.

## 0.8.11

- AI autocomplete now defaults to **on** once an AI provider is configured; turn it off under AI provider settings if you do not want it.

## 0.8.10

- **Detect models**: enter the base URL and API key, press **Detect models** and pick from the provider's model list instead of typing the name (with **Type** to fall back to a custom model).
- **AI autocomplete (opt-in)**: enable it in the AI panel settings, then press **⌘I** in the SQL editor. The configured provider returns a continuation at the caret; **Tab** inserts it, **Esc** dismisses it.
- Sends only the SQL text plus dialect, database name and referenced table/column names and types — never rows, passwords or tokens.
- New `POST /ai/models` and `POST /ai/complete` endpoints; `ai_complete` is stored with the AI config and rejected server-side when off.

## 0.8.9

- Alias-aware SQL autocomplete: typing `c.` lists the columns of the table aliased `c`, and columns from every table referenced in `FROM`/`JOIN` are suggested.
- Fuzzy matching with ranked results across keywords, tables, columns and functions, plus a detail label showing the source table/schema.
- `⌘Space` / `Ctrl+Space` opens the suggestion list manually; `⌘Space` at the end of a line no longer requires 2 typed characters.

## 0.8.8

- Export the current table as **CSV**, **JSON** or **SQL INSERTs** from the table right-click menu or the **More** menu; exports respect active filters and sort.
- Table right-click menu: **Open**, **Export as CSV/JSON/SQL**, **Copy name** and **Delete table…** (write-enabled SQL connections).
- **Quick panel** (`⌘P` / `Ctrl+P`): jump to tables, views, schemas, functions or connections, or run actions such as new SQL tab, toggle theme, settings and close connection.
- SQL editor syntax highlighting for keywords, strings, numbers, comments and function calls.
- JSON/JSONB cells open a large editor modal with **Format**, **NULL**, Cancel and Save.
- New `POST /table/export`, `POST /table/drop` and `GET /connections/{id}/functions` endpoints.

## 0.6.12

- Table tabs are flat underline tabs instead of boxed chips.
- Navigating between tables replaces the current tab while it is pristine (no filters/sort/limit/column changes); a new tab opens only after a modification.

## 0.6.11

- Right-click a connection → **Clone connection**: duplicates it with encrypted credentials, flags and settings, named "(copy)".

## 0.6.10

- Header gives the connection name `flex-1` (no more "C.."), hides the host line below 2xl, and drops the competing spacer; the full name stays readable.

## 0.6.9

- Connection rail: open connections as a compact icon rail; click to switch, right-click to remove, `+` opens the picker.
- Open database dialog from the header/rail database icon: search databases, Open or New.
- The full connections list no longer takes sidebar space.

## 0.6.8

- Data toolbar is one compact row: secondary actions are icon-only and Export/Copy/Chart/Import live in a More menu; no wrapping.

## 0.6.7

- ClickHouse header edit form lists saved header names (values stay encrypted) and states that new lines replace the saved set.

## 0.6.6

- ClickHouse/HTTP requests send a browser User-Agent by default, avoiding Cloudflare Bot Fight Mode error 1010; custom `User-Agent` headers override it case-insensitively.

## 0.6.5

- HTTPS requests from ClickHouse and HTTP gateway connections use the bundled certifi CA store, fixing `CERTIFICATE_VERIFY_FAILED` in the packaged app.

## 0.6.4

- ClickHouse: port 443 implies https when SSL mode is `prefer`, so Cloudflare/HTTPS endpoints do not receive a plain HTTP request.

## 0.6.3

- ClickHouse: a full `https://host[:port][/path]` in the Host field is accepted and normalized (443 + require for https); clearer request errors include the resolved URL.

## 0.6.2

- Generate a dialect-correct SELECT from the current table, enabled filters, order and limit; preview with Copy / Open in SQL.

## 0.6.1

- ClickHouse: optional HTTP path and encrypted custom HTTP headers (Cloudflare Access service tokens, API gateway headers).

## 0.6.0

- Schema tab is a structure grid (columns with charset, collation, nullable, default, extra, FK, comment; index grid) instead of a DDL block; DDL moved to a button.
- Multi-row filter panel with per-row enable checkbox, Apply, Apply all and disabled-filter skipping in WHERE.
- SQL toolbar: Save / Saved query buttons.
- Backup & restore endpoints for connections + saved views + saved queries (optional encrypted passwords).
- Preference storage for notifications and appearance.

## 0.5.0

- **Multi-database AI agent**: `/ai/catalog` + `/ai/agent`; the agent inspects schemas on demand, plans one read-only statement per database (max 3) and a SQLite join.
- Result sets are joined locally in in-memory SQLite; only schema, SQL, row counts and errors reach the provider.
- AI panel scope bar (all / current / none), per-source SQL blocks, local-join block, merged result and step log.
- Per-connection **AI can see this schema** and **AI can run read-only queries** switches; inspect-only mode.
- Agent reads (`ai_read`) go to the audit log; no production notification for reads.

## 0.4.0

- AI setup assistant on the picker: describe a database and get a field-by-field draft; secrets are stripped server-side.
- Settings (⌘,): updates, native notifications + test, AI provider, data path.

## 0.3.5

- Conversational replies without SQL.

## 0.3.4

- Cursor-style AI chat panel: thread, thought line, SQL block, composer.

## 0.3.3

- AI chat with history (multi-turn), read-only SQL.

## 0.2.0

- **SQLite** connections: open a local `.db` file (path instead of host/port), read-only via `mode=ro`.
- SQLite schema tree (`sqlite_master`), typed columns (`PRAGMA table_info`), indexes, DDL, inline edit/insert/delete, filters, CSV import/export, add/drop/rename column, index create/drop.
- SQLite statements run one at a time inside a transaction (stdlib `sqlite3`); BLOBs render as UTF-8 text or hex.
- Connection form: SQLite hides host/port/user/password/SSL/SSH and asks for a **Database file**.
- Activity drawer shows a SQLite-specific note (no server sessions).

## 0.1.0

First public release.

- Connections: PostgreSQL, MySQL/MariaDB, ClickHouse, MCP query tools, HTTP query gateways.
- SSH tunnel and custom tunnel command (SSM, cloudflared, bastion scripts) with `tunnel_env`.
- Encrypted credentials (AES-GCM) and 0600 connection store.
- Schema tree, DB switcher, per-database labels with WordPress auto-detect.
- Data grid: tabs, typed inline editors, insert/delete, row filters (case-insensitive contains), saved views, column show/hide, row detail, virtualized rows, Load more, copy/multi-select.
- SQL: autocomplete, formatter, history, saved queries, CSV, charts.
- Schema: DDL, cross-connection diff, add/drop/rename column, index editor.
- CSV import and whole-table export.
- Serialized-PHP parse/fix; WordPress Site tab.
- Production approvals (Telegram notice + Approvals), audit log, read-only guard.
- Activity monitor.
- Agent tools `db_connections`, `db_query` (read-only).
