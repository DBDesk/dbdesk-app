# DB Desk, drawn with Rune

Phase 1 of moving the desktop shell off the webview. This crate is **not** what ships yet: `src-tauri/`
(the Tauri app) and `ui/` (the React UI that also serves the browser client and the Hermes plugin) are
untouched and remain the released product until Rune reaches parity.

## Why this exists

Rune (`anomalyco/rune`) draws its own window: renderer, text, layout, input. That removes the thing that
caused the complaints the webview made unavoidable — a title bar the platform paints for us, a grid that
pays for DOM and CSS it does not use, and a frame whose drag region we cannot see.

## What phase 1 shows

The frame, and the parts of the app that decide whether a table browser can even be built this way:

| Piece | Where |
|---|---|
| Title band we own, and `window_drag()` on it | `title_bar` |
| Toolbar with connection name and badges | `toolbar` |
| Sidebar table list, keyboard-activatable | `sidebar` |
| Tab strip with an active accent | `tab_strip` |
| Grid: table's own column order, per-column type, numeric right-aligned, zebra rows | `grid` |
| Footer counts and status bar | `footer`, `status_bar` |

Data is a fixture shaped exactly like `POST /api/table/rows` returns, so the next step is a transport
swap against the existing Python sidecar, not a rewrite of the views.

## Build and look at it

```sh
cargo run                                     # the window
cargo run -- --snap out.png --scene customers  # headless render (needs `tooling`)
cargo test                                    # layout + interaction tests, no window needed
```

`tooling` is already enabled in `Cargo.toml`; a release build without it ignores `--snap`, `--tree`,
`--script` and `--html`.

Headless on a machine with no display also needs `xvfb-run -a` — Rune still creates a window for the
renderer, even when the frame is captured to a PNG.

## Rune is pre-release

It publishes no crate and has no tagged release, so the dependency is pinned to one verified `dev` rev
(`fbbf715b559fdd95acc034b2d71f90547922d6f3`). Bumping it is a deliberate act: rebuild, re-render the
scenes, compare.

## Measured on this machine (Linux, software Vulkan)

| | |
|---|---|
| Release binary, this app | 45.1 MB |
| First frame, headless | 243 ms (330 instances, 112 layout nodes) |
| Deps build from scratch | ~15 min, 3.1 GB of `target/` |
| System packages needed to link | `libxkbcommon-dev`, `libfontconfig1-dev` |
