#!/usr/bin/env bash
# Start the real sidecar with a temporary home and a known SQLite database, then seed one connection.
# Playwright owns this process: when the run ends, the trap removes the database and kills the sidecar.
set -euo pipefail

export PATH="$HOME/.cargo/bin:/opt/homebrew/bin:/usr/local/bin:$PATH"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
PORT="${DBDESK_E2E_PORT:-8970}"
HOME_DIR="$(mktemp -d)"
DB="$(mktemp).db"
PID=""

cleanup() {
  if [ -n "$PID" ]; then kill "$PID" 2>/dev/null || true; fi
  rm -rf "$HOME_DIR" "$DB"
}
trap cleanup EXIT INT TERM

python3 - "$DB" <<'PY'
import sqlite3
import sys

db = sqlite3.connect(sys.argv[1])
db.execute(
    "create table people ("
    "id integer primary key, "
    "name text, "
    "reference_generated text, "
    "created_on text)"
)
for name, reference in [("Ali", "ref-a"), ("Siti", "ref-b"), ("Alina", "ref-c"), ("Bob", "ref-d")]:
    db.execute(
        "insert into people (name, reference_generated, created_on) values (?, ?, ?)",
        (name, reference, "2026-09-17T02:53:13"),
    )
db.commit()
db.close()
PY

# Reuse the release binary CI already built for the Rust tests; a cold debug build with bundled DuckDB can
# outlast Playwright's web-server window.
BIN="$ROOT/src-sidecar/target/release/dbdesk-sidecar"
if [ ! -x "$BIN" ] || find "$ROOT/src-sidecar/src" "$ROOT/src-sidecar/Cargo.toml" -newer "$BIN" | grep -q .; then
  cargo build --release --manifest-path "$ROOT/src-sidecar/Cargo.toml" --quiet
fi
(cd "$ROOT" && DBDESK_HOME="$HOME_DIR" DBDESK_PORT="$PORT" \
  "$BIN" >/tmp/dbdesk-e2e-sidecar.log 2>&1) &
PID=$!

for _ in $(seq 1 120); do
  if curl -fsS "http://127.0.0.1:$PORT/api/health" >/dev/null 2>&1; then break; fi
  sleep 0.25
done

BODY="$(python3 - "$DB" <<'PY'
import json
import sys
print(json.dumps({
    "name": "E2E SQLite",
    "kind": "sqlite",
    "dbname": sys.argv[1],
    "readonly": True,
}, ensure_ascii=False))
PY
)"

curl -fsS -X POST -H 'content-type: application/json' -d "$BODY" \
  "http://127.0.0.1:$PORT/api/connections" >/dev/null

# Keep this script alive for the lifetime of the test run; Playwright kills it.
wait "$PID"
