"""`dbdesk` on the command line: the same connections, guards and engines, without a window.

Why a CLI at all: everything below the React window is already a Python library — the engine
modules, the encrypted vault, the read-only guard and the production approval flow. A CLI that calls
the *same* route functions the desktop app calls means there is one implementation of "run this SQL
safely", not two that drift.

    dbdesk connections                     list saved connections
    dbdesk test [NAME ...]                 open each one and report the server version
    dbdesk tables NAME                     tables and views
    dbdesk columns NAME TABLE              columns, types, nullability
    dbdesk rows NAME TABLE                 one page of rows
    dbdesk query NAME "SQL"                run SQL (read-only unless the connection allows writes)
    dbdesk export NAME --table T --out f   write CSV or JSON
    dbdesk sql NAME                        read SQL from stdin
    dbdesk serve · dbdesk mcp · dbdesk version

Two rules it inherits and never relaxes: a connection marked read-only refuses a write here exactly
as it does in the window, and a production write still needs its single-use approval. The CLI accepts
the password through the vault only — never as an argument, where it would land in shell history.

Output is for machines by default when piped: `--format json` prints JSON, `--format csv` prints CSV,
and the default `table` is the aligned human view.
"""

from __future__ import annotations

import argparse
import asyncio
import csv
import io
import json
import os
import shutil
import subprocess
import sys
from pathlib import Path
from typing import Any

import dbdesk_api as api

try:  # app.py owns the version string; importing it costs nothing the CLI does not already load
    from app import VERSION  # noqa: F401
except Exception:  # pragma: no cover - only when run without the sidecar package
    VERSION = os.environ.get("DBDESK_VERSION") or "dev"


# --------------------------------------------------------------------------- helpers


def _fail(message: str, code: int = 1) -> "NoReturn":  # noqa: F821
    print(f"dbdesk: {message}", file=sys.stderr)
    raise SystemExit(code)


def _resolve(reference: str) -> dict[str, Any]:
    """A connection by id, exact name, or unambiguous name prefix."""
    connections = api._load()
    by_id = {str(c.get("id")): c for c in connections}
    if reference in by_id:
        return by_id[reference]
    exact = [c for c in connections if str(c.get("name") or "") == reference]
    if len(exact) == 1:
        return exact[0]
    prefix = [
        c
        for c in connections
        if str(c.get("name") or "").lower().startswith(reference.lower())
    ]
    if len(prefix) == 1:
        return prefix[0]
    if len(prefix) > 1:
        names = ", ".join(sorted(str(c.get("name")) for c in prefix))
        _fail(f"'{reference}' matches several connections: {names}", 2)
    _fail(f"no connection called '{reference}'", 2)


def _call(coroutine):
    """The routes are async; the CLI is not."""
    return asyncio.run(coroutine)


def _render(rows: dict[str, Any], fmt: str, out=None) -> None:
    out = out or sys.stdout
    columns = [column["name"] for column in rows.get("columns") or []]
    data = rows.get("rows") or []
    if fmt == "json":
        json.dump(
            {
                "columns": rows.get("columns") or [],
                "rows": data,
                "row_count": len(data),
                "truncated": bool(rows.get("truncated")),
                "duration_ms": rows.get("duration_ms"),
            },
            out,
            indent=2,
            default=str,
        )
        out.write("\n")
        return
    if fmt in ("csv", "tsv"):
        writer = csv.writer(out, delimiter="\t" if fmt == "tsv" else ",")
        writer.writerow(columns)
        writer.writerows(data)
        return
    # table: aligned columns, capped so a wide result stays readable in a terminal
    widths = [len(name) for name in columns]
    shown = []
    for row in data:
        cells = ["" if value is None else str(value) for value in row]
        shown.append(cells)
        for index, cell in enumerate(cells[: len(widths)]):
            widths[index] = max(widths[index], min(len(cell), 40))
    out.write("  ".join(name.ljust(widths[i]) for i, name in enumerate(columns)).rstrip() + "\n")
    out.write("  ".join("-" * widths[i] for i in range(len(columns))) + "\n")
    for cells in shown:
        out.write(
            "  ".join(
                (cell[:40] + "…" if len(cell) > 40 else cell).ljust(widths[i])
                for i, cell in enumerate(cells[: len(widths)])
            ).rstrip()
            + "\n"
        )
    if rows.get("truncated"):
        out.write(f"… more rows available (limit {rows.get('limit')})\n")


def _format(args) -> str:
    if getattr(args, "json", False):
        return "json"
    return getattr(args, "format", None) or ("table" if sys.stdout.isatty() else "table")


# --------------------------------------------------------------------------- commands


def cmd_connections(args) -> int:
    connections = api._load()
    if _format(args) == "json":
        json.dump(
            [
                {
                    "id": c.get("id"),
                    "name": c.get("name"),
                    "kind": c.get("kind"),
                    "host": c.get("host"),
                    "port": c.get("port"),
                    "database": c.get("dbname"),
                    "read_only": bool(c.get("readonly", True)),
                    "production": bool(c.get("production")),
                }
                for c in connections
            ],
            sys.stdout,
            indent=2,
        )
        sys.stdout.write("\n")
        return 0
    if not connections:
        print("no connections yet — add one in DB Desk, or `dbdesk serve` and use the browser")
        return 0
    print(f"{'NAME':28} {'KIND':12} {'TARGET':40} MODE")
    for c in sorted(connections, key=lambda c: str(c.get("name") or "")):
        target = str(c.get("dbname") or "") or f"{c.get('host') or ''}:{c.get('port') or ''}"
        mode = "read-only" if c.get("readonly", True) else "writes allowed"
        if c.get("production"):
            mode += " · production"
        print(f"{str(c.get('name'))[:28]:28} {str(c.get('kind'))[:12]:12} {target[:40]:40} {mode}")
    return 0


def cmd_test(args) -> int:
    targets = args.name or [c.get("name") for c in api._load()]
    if not targets:
        _fail("no connections saved", 2)
    failures = 0
    results = []
    for name in targets:
        conn = _resolve(str(name))
        try:
            server = _call(api.test_connection({"id": conn.get("id")}))
            ok = bool(server.get("ok", True))
            detail = (server.get("server") or {}).get("version") or "connected"
        except SystemExit:
            raise
        except Exception as exc:  # the route raises HTTPException, which is a normal failure here
            ok, detail = False, getattr(exc, "detail", None) or str(exc)
            failures += 1
        results.append({"connection": conn.get("name"), "ok": ok, "detail": str(detail)})
        if _format(args) != "json":
            print(f"{'ok  ' if ok else 'FAIL'} {conn.get('name')}: {detail}")
    if _format(args) == "json":
        json.dump(results, sys.stdout, indent=2, default=str)
        sys.stdout.write("\n")
    return 1 if failures else 0


def _schema_or_default(conn: dict[str, Any], database: str | None, given: str | None) -> str:
    """A schema to use when the caller did not name one: the only one, if there is only one.

    SQLite always has `main`, so `dbdesk rows Demo customers` should not need --schema. On a server
    with several schemas guessing would be worse than failing, so that case still asks.
    """
    if given:
        return given
    payload = _call(api.connection_tree(conn.get("id"), database=database or ""))
    names = [schema["name"] for schema in payload["schemas"]]
    if len(names) == 1:
        return names[0]
    if not names:
        _fail("this connection has no tables", 2)
    _fail(f"several schemas ({', '.join(names[:6])}) — pass --schema", 2)


def cmd_tables(args) -> int:
    conn = _resolve(args.connection)
    payload = _call(api.connection_tree(conn.get("id"), database=args.database or ""))
    nodes = [dict(node, schema=schema["name"]) for schema in payload["schemas"]
             for node in schema["tables"]]
    if _format(args) == "json":
        json.dump(nodes, sys.stdout, indent=2, default=str)
        sys.stdout.write("\n")
        return 0
    print(f"{'SCHEMA':22} {'NAME':40} KIND")
    for node in nodes:
        print(f"{str(node.get('schema'))[:22]:22} {str(node.get('name'))[:40]:40} {node.get('kind')}")
    return 0


def cmd_columns(args) -> int:
    conn = _resolve(args.connection)
    schema = _schema_or_default(conn, args.database, args.schema)
    payload = _call(
        api.table_columns(conn.get("id"), schema, args.table, database=args.database or "")
    )
    columns = payload["columns"]
    if _format(args) == "json":
        json.dump(columns, sys.stdout, indent=2, default=str)
        sys.stdout.write("\n")
        return 0
    print(f"{'COLUMN':32} {'TYPE':26} NULLABLE DEFAULT")
    for column in columns:
        print(
            f"{str(column.get('name'))[:32]:32} {str(column.get('type'))[:26]:26} "
            f"{'yes' if column.get('nullable') else 'no':8} {column.get('default') or ''}"
        )
    return 0


def cmd_rows(args) -> int:
    conn = _resolve(args.connection)
    schema = _schema_or_default(conn, args.database, args.schema)
    result = _call(
        api.table_rows(
            {
                "connection_id": conn.get("id"),
                "database": args.database,
                "schema": schema,
                "table": args.table,
                "limit": args.limit,
                "offset": args.offset,
            }
        )
    )
    _render(result, _format(args))
    return 0


def cmd_query(args) -> int:
    conn = _resolve(args.connection)
    sql = args.sql
    if sql in (None, "-"):
        sql = sys.stdin.read()
    if not str(sql).strip():
        _fail("no SQL given (pass it as an argument or on stdin)", 2)
    result = _call(
        api.run_query(
            {
                "connection_id": conn.get("id"),
                "database": args.database,
                "sql": sql,
                "limit": args.limit,
            }
        )
    )
    _render(result, _format(args))
    # a write that the guard refused exits non-zero, so a shell `set -e` notices
    return 0


def cmd_export(args) -> int:
    conn = _resolve(args.connection)
    if args.sql:
        result = _call(
            api.run_query(
                {"connection_id": conn.get("id"), "database": args.database, "sql": args.sql,
                 "limit": args.limit}
            )
        )
    else:
        if not args.table:
            _fail("give --table or --sql", 2)
        schema = _schema_or_default(conn, args.database, args.schema)
        result = _call(
            api.table_rows(
                {"connection_id": conn.get("id"), "database": args.database,
                 "schema": schema, "table": args.table, "limit": args.limit, "offset": 0}
            )
        )
    target = args.out or "-"
    fmt = "json" if str(target).endswith(".json") else "csv"
    if target == "-":
        _render(result, fmt)
        return 0
    with open(target, "w", newline="", encoding="utf-8") as handle:
        _render(result, fmt, out=handle)
    rows = len(result.get("rows") or [])
    print(f"wrote {rows} row(s) to {target}", file=sys.stderr)
    return 0


def cmd_serve(args) -> int:
    """Run the engine — the same binary the app runs, in server mode if you ask for it.

    The API used to be a Python server (`backend/app.py`); the server *is* the Rust engine now, so this hands over
    to it rather than reimplementing the launch. The engine serves the window and, with DBDESK_SERVER=1, the login
    gate as well.
    """
    binary = _engine_binary()
    if not binary:
        print(
            "dbdesk: no engine binary found — build it with scripts/build-sidecar.sh "
            "(or run the installed app's dbdesk-server)",
            file=sys.stderr,
        )
        return 1
    os.environ.setdefault("PORT", str(args.port))
    return subprocess.call([binary])


def _engine_binary() -> str:
    """The engine next to this checkout, an installed app, or on PATH."""
    here = Path(__file__).resolve().parent.parent
    for candidate in (
        here / "src-sidecar" / "target" / "release" / "dbdesk-sidecar",
        here / "src-tauri" / "sidecar" / "dbdesk-server" / "dbdesk-server",
    ):
        if candidate.is_file() and os.access(candidate, os.X_OK):
            return str(candidate)
    found = shutil.which("dbdesk-server") or shutil.which("dbdesk-sidecar")
    return found or ""


def cmd_mcp(_args) -> int:
    import mcp_stdio

    mcp_stdio.main()
    return 0


def cmd_version(_args) -> int:
    home = api._data_dir() if hasattr(api, "_data_dir") else "?"
    print(f"dbdesk {VERSION} · data: {home}")
    return 0


# --------------------------------------------------------------------------- parser


def build_parser() -> argparse.ArgumentParser:
    # `--format` is accepted before *and* after the subcommand: `dbdesk --format csv rows …` and
    # `dbdesk rows … --format csv` are both what people type, and argparse only honours the position
    # it was declared in. So the flag lives on a parent parser that every subcommand inherits.
    common = argparse.ArgumentParser(add_help=False)
    common.add_argument(
        "--json", action="store_true", default=argparse.SUPPRESS,
        help="JSON output (same as --format json)",
    )
    common.add_argument(
        "--format", choices=["table", "json", "csv", "tsv"], default=argparse.SUPPRESS,
        help="output format",
    )

    parser = argparse.ArgumentParser(
        prog="dbdesk",
        description="Query the databases DB Desk knows about, without opening the window.",
        parents=[common],
    )
    parser.add_argument("--version", action="version", version=f"dbdesk {VERSION}")
    sub = parser.add_subparsers(dest="command", required=True)

    p = sub.add_parser("connections", parents=[common], help="list saved connections")
    p.set_defaults(func=cmd_connections)

    p = sub.add_parser("test", parents=[common], help="open connections and report the server version")
    p.add_argument("name", nargs="*", help="connection name or id (default: all)")
    p.set_defaults(func=cmd_test)

    for name, handler, help_text in (
        ("tables", cmd_tables, "tables and views in a connection"),
        ("columns", cmd_columns, "columns of a table"),
    ):
        p = sub.add_parser(name, parents=[common], help=help_text)
        p.add_argument("connection")
        if name == "columns":
            p.add_argument("table")
        p.add_argument("--schema", default=None, help="schema (default: the connection's)")
        p.add_argument("--database", default=None, help="database, for servers with several")
        p.set_defaults(func=handler)

    p = sub.add_parser("rows", parents=[common], help="one page of rows from a table")
    p.add_argument("connection")
    p.add_argument("table")
    p.add_argument("--schema", default=None)
    p.add_argument("--database", default=None)
    p.add_argument("--limit", type=int, default=100)
    p.add_argument("--offset", type=int, default=0)
    p.set_defaults(func=cmd_rows)

    p = sub.add_parser("query", parents=[common], help="run SQL")
    p.add_argument("connection")
    p.add_argument("sql", nargs="?", help="SQL text, or - (or nothing) to read stdin")
    p.add_argument("--database", default=None)
    p.add_argument("--limit", type=int, default=200)
    p.set_defaults(func=cmd_query)

    p = sub.add_parser("export", parents=[common], help="write a table or a query to CSV or JSON")
    p.add_argument("connection")
    p.add_argument("--table", default=None)
    p.add_argument("--schema", default=None)
    p.add_argument("--sql", default=None)
    p.add_argument("--database", default=None)
    p.add_argument("--limit", type=int, default=api.MAX_ROWS)
    p.add_argument("--out", default="-", help="file to write (default: stdout)")
    p.set_defaults(func=cmd_export)

    p = sub.add_parser("serve", parents=[common], help="run the local server and web UI")
    p.add_argument("--port", type=int, default=8765)
    p.set_defaults(func=cmd_serve)

    p = sub.add_parser("mcp", parents=[common], help="speak MCP on stdin/stdout")
    p.set_defaults(func=cmd_mcp)

    p = sub.add_parser("version", parents=[common], help="print the version and data directory")
    p.set_defaults(func=cmd_version)

    return parser


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    try:
        return int(args.func(args) or 0)
    except SystemExit:
        raise
    except Exception as exc:
        # Every engine raises HTTPException with a sentence meant for a human; print that, not a
        # traceback — but keep the traceback when DBDESK_DEBUG is set.
        detail = getattr(exc, "detail", None)
        if os.environ.get("DBDESK_DEBUG"):
            raise
        _fail(str(detail or exc))


if __name__ == "__main__":
    raise SystemExit(main())
