# Android

DB Desk on a phone runs the **same sidecar as the desktop**, bundled inside the APK, and talks to it on
`127.0.0.1` exactly as the desktop window does. Nothing is proxied and no server is required: the phone holds the
connections, the credentials and the work.

This is a decision record as much as a page: two engines are deliberately left out, and the reasons are the kind
that get re-litigated unless they are written down.

## Two engines are out, on purpose

| Engine | Why not | What happens if you open one |
|---|---|---|
| **DuckDB** | `libduckdb-sys` compiles the DuckDB C++ engine with the NDK. It would add roughly 60–100 MB to every APK — larger than the rest of the app | The connection is listed and refused with a clear message |
| **Oracle** | Oracle Instant Client has no Android build, so there is nothing to link against | Same: listed, refused, with the reason |

Both remain on the desktop, where they cost nothing extra. Oracle connections on a phone go through **server mode**
instead: point the phone at a DB Desk server on the machine that has the client.

Everything else is in: PostgreSQL, MySQL/MariaDB, SQL Server, MongoDB, Redis, ClickHouse, Cassandra, SQLite, HTTP/REST,
MCP, and SSH tunnels (`russh` is pure Rust).

## What has to be true for this to build

1. `duckdb` and `oracle` become **optional Cargo features** (`duckdb`, `oracle`), on by default on desktop and off for
   Android. Today they are unconditional dependencies in `src-sidecar/Cargo.toml`.
2. Their code paths are gated with `#[cfg(feature = …)]`, and an attempt to open one of those connections returns a
   sentence — not a panic and not a silent empty grid.
3. The sidecar cross-compiles for `aarch64-linux-android`, is packaged with the APK, started at launch, and stopped
   when the app is closed.
4. File engines (SQLite) open **inside the app's storage directory** — Android does not hand an app arbitrary paths.
5. The UI is adapted for touch (no hover, no keyboard shortcuts) after the engines work, not before.

## Status

Phase 1 target: SQLite and PostgreSQL end to end in an installable APK, with no server anywhere. Steps 1–3 above are
the work; this page records the decision so it is not reopened as a surprise.
