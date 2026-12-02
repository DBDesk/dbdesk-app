#!/usr/bin/env bash
# Build the Rust sidecar and stage it, with the UI, for the Tauri bundle.
#
# There is no Python in this path: `src-sidecar` is the engine, `ui/dist` is the window, and what lands in
# src-tauri/sidecar is exactly those two things.
set -euo pipefail

ROOT=$(cd -- "$(dirname -- "$0")/.." && pwd)
cd "$ROOT"

TARGET=${TARGET:-}
PROFILE=${PROFILE:-release}

# Oracle's client library is loaded at run time, so the build has to find it and the bundle has to carry it.
ORACLE_IC=${ORACLE_IC:-/opt/oracle-ic/instantclient_23_26}
if [ -d "$ORACLE_IC" ]; then
    export ORACLE_HOME="$ORACLE_IC"
    export LD_LIBRARY_PATH="$ORACLE_IC${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
else
    echo "warning: Oracle Instant Client not found at $ORACLE_IC; the Oracle engine will not load" >&2
fi

# Windows puts .exe on the artifact; the staged name stays what the shell looks for
EXE=""
case "$(uname -s)" in
    MINGW*|MSYS*|CYGWIN*) EXE=".exe" ;;
esac

echo "=== building the sidecar ($PROFILE${TARGET:+, $TARGET})"
if [ -n "$TARGET" ]; then
    cargo build --manifest-path src-sidecar/Cargo.toml --"$PROFILE" --target "$TARGET"
    BIN="src-sidecar/target/$TARGET/$PROFILE/dbdesk-sidecar$EXE"
else
    cargo build --manifest-path src-sidecar/Cargo.toml --"$PROFILE"
    BIN="src-sidecar/target/$PROFILE/dbdesk-sidecar$EXE"
fi
if [ ! -f "$BIN" ]; then
    echo "the sidecar binary is missing at $BIN" >&2
    exit 1
fi

echo "=== building the window"
(cd ui && npm run build --silent)

echo "=== staging"
rm -rf src-tauri/sidecar
mkdir -p src-tauri/sidecar/dbdesk-server
cp "$BIN" "src-tauri/sidecar/dbdesk-server/dbdesk-server$EXE"
chmod 755 "src-tauri/sidecar/dbdesk-server/dbdesk-server$EXE"
cp -R ui/dist src-tauri/sidecar/dbdesk-server/ui

# Oracle loads its client by name at run time. Those libraries are ~300 MB, which is most of an installer, so
# they are NOT bundled by default: a machine with Oracle already has an Instant Client, and the Oracle engine
# reports plainly when it cannot find one. Set DBDESK_BUNDLE_ORACLE=1 to carry them inside the app.
if [ "${DBDESK_BUNDLE_ORACLE:-0}" = "1" ] && [ -d "$ORACLE_IC" ] && [ "$(uname -s)" = "Linux" ]; then
    mkdir -p src-tauri/sidecar/dbdesk-server/oracle
    cp "$ORACLE_IC"/libclntsh.so.* "$ORACLE_IC"/libclntshcore.so* "$ORACLE_IC"/libnnz.so "$ORACLE_IC"/libociei.so \
        src-tauri/sidecar/dbdesk-server/oracle/ 2>/dev/null || true
    # the loader asks for the unversioned name, which is a symlink to the one real copy
    (cd src-tauri/sidecar/dbdesk-server/oracle && ln -sf "libclntsh.so.23.1" libclntsh.so)
fi

echo "sidecar ready: src-tauri/sidecar/dbdesk-server/dbdesk-server ($(du -sh src-tauri/sidecar/dbdesk-server | cut -f1))"
