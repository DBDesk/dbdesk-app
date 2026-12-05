fn main() {
    ensure_frontend_dist();
    tauri_build::build()
}

/// Make `../ui/dist` exist before `tauri::generate_context!()` is expanded, with a page that says what to run.
///
/// Tauri's codegen panics outright when `frontendDist` is missing:
///
/// ```text
/// The `frontendDist` configuration is set to "../ui/dist" but this path doesn't exist
/// ```
///
/// That is the state of *every fresh clone* — `ui/dist/` is built, not committed — so a plain `cargo check` in
/// `src-tauri` fails, and CodeQL's Rust extractor reports it as a macro-expansion error on the
/// `.build(tauri::generate_context!())` line instead of extracting the expression. The failure was never about our
/// code: it is a missing directory the macro refuses to live without.
///
/// A placeholder is the smallest honest way to remove that precondition: static analysis and `cargo check` see a
/// complete crate, and anyone who builds without the UI gets a page telling them what to run instead of a panic
/// inside a macro. Real builds are unaffected — `npm --prefix ui run build` empties and rewrites this directory
/// (vite cleans `outDir`), and CI builds the UI before it builds the app.
fn ensure_frontend_dist() {
    let manifest =
        std::path::PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("cargo sets CARGO_MANIFEST_DIR"));
    let dist = manifest.join("../ui/dist");
    let index = dist.join("index.html");
    if index.exists() {
        return;
    }
    if std::fs::create_dir_all(&dist).is_err() {
        // If the directory cannot be created, let Tauri's own error explain the real problem.
        return;
    }
    let _ = std::fs::write(&index, PLACEHOLDER);
    println!("cargo:warning=ui/dist was missing; wrote a placeholder page so the context can be generated");
}

const PLACEHOLDER: &str = r#"<!doctype html>
<html lang="en">
  <head>
    <meta charset="utf-8" />
    <meta name="viewport" content="width=device-width, initial-scale=1" />
    <title>DB Desk — the window has not been built</title>
    <style>
      :root { color-scheme: light dark; }
      body {
        margin: 0; min-height: 100vh; display: grid; place-items: center;
        font: 15px/1.55 ui-sans-serif, -apple-system, BlinkMacSystemFont, 'Segoe UI', Arial, sans-serif;
        background: Canvas; color: CanvasText;
      }
      main { width: min(560px, calc(100vw - 48px)); }
      h1 { font-size: 18px; margin: 0 0 10px; }
      p { margin: 0 0 14px; color: GrayText; }
      code {
        display: inline-block; padding: 3px 7px; border-radius: 6px;
        background: color-mix(in srgb, CanvasText 8%, transparent);
        font: 13px/1.4 ui-monospace, SFMono-Regular, Menlo, monospace;
      }
    </style>
  </head>
  <body>
    <main>
      <h1>This build has no window in it</h1>
      <p>
        The app was compiled without its UI: <code>ui/dist</code> did not exist, so the build put this page there
        instead of failing. Nothing is broken — the interface was simply not built yet.
      </p>
      <p>Build it, then build the app again:</p>
      <p><code>npm --prefix ui install &amp;&amp; npm --prefix ui run build</code></p>
      <p><code>npm run tauri build</code></p>
    </main>
  </body>
</html>
"#;
