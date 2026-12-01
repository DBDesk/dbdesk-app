# DB Desk's backend, in Rust

Phase B1 of the move off Python. Same store, same vault, same JSON — so the window, the browser client and
the Hermes plugin cannot tell which backend answered.

```sh
DBDESK_HOME=/path/to/home DBDESK_PORT=8946 cargo run --release
curl -s localhost:8946/api/health
```

## Why, in one measurement

| | |
|---|---|
| Python sidecar, launch to first answer | **1,305 / 1,350 / 1,555 ms** |
| This binary, same measurement | **41 / 41 / 69 ms** |
| Binary size | **5.0 MB** (versus a bundled CPython) |

That delay is what the window spends before it can show a table, every launch.

## What B1 covers

| Route | SQLite | PostgreSQL |
|---|---|---|
| `GET /api/health` | ✓ | ✓ |
| `GET /api/connections` | ✓ (secrets stripped) | ✓ |
| `GET /api/connections/{id}/tree` | ✓ | ✓ |
| `POST /api/table/rows` | ✓ | ✓ |
| `POST /api/query` | ✓ (read-only) | ✓ (read-only) |

Anything else — ClickHouse, SQL Server, DuckDB, Oracle, Vertica, Cassandra, REST, cloud, MCP — answers with
the reason it is not here yet, naming the engine, instead of a silent empty page.

## Two decisions worth knowing

**Secrets are opened exactly as Python seals them**: AES-256-GCM, key in `data/vault.key`, `dbdesk` as
associated data, `v1:` + base64url(nonce ‖ ciphertext+tag). A test seals a value with a raw key and reads it
back through the store, so the two backends really can take turns on the same home.

**PostgreSQL rows arrive as one `to_json` document per row**, not through a decode arm per type. `NUMERIC`,
`timestamptz`, arrays and `jsonb` then come out the way the server formats them — `1234567.89` is a JSON
number, a timestamp is an ISO string, `{k:1}` stays an object — instead of the quiet NULL a missing mapping
produces. The column list still comes from `prepare`, so the order is the query's, not the JSON object's.

## Not here yet

- Writes. `/api/query` refuses anything that is not a read, and says so.
- SSH tunnels, import/export, AI proxying, approvals — B3.
- One `to_json` round trip costs a second prepare per query; batching that is a later optimisation, measured
  before it is written.
