//! DB Desk Mobile — the same sidecar the desktop runs, bundled inside the APK.
//!
//! The phone carries its own backend: the Rust sidecar is packaged as a resource, copied into the app's data
//! directory at launch, given the execute bit, and started on a loopback port. The webview then loads
//! `http://127.0.0.1:<port>/` — the same UI the desktop shows, talking to the same JSON. No server is needed
//! anywhere, and credentials never leave the device.
//!
//! Two engines are not in this build (DuckDB: its C++ engine would add 60-100 MB to the APK; Oracle: Instant Client
//! has no Android build). Their connections are listed and refused with a sentence, which the sidecar already does.

use std::process::{Child, Command};
use std::sync::Mutex;

use tauri::{Manager, RunEvent};

/// Loopback port the sidecar listens on. Fixed so the webview URL is known before the process answers.
const PORT: u16 = 8975;

struct Sidecar(Mutex<Option<Child>>);

/// Copy the packaged binary somewhere executable, then start it with the app's own data directory.
fn start_sidecar(app: &tauri::App) -> Result<Child, String> {
    let resource = app
        .path()
        // the path is the one bundle.resources names: resources keep their relative path under Resource
        .resolve("sidecar/dbdesk-sidecar", tauri::path::BaseDirectory::Resource)
        .map_err(|error| format!("sidecar resource: {error}"))?;
    let data = app.path().app_data_dir().map_err(|error| format!("app data dir: {error}"))?;

    // The APK's assets are not executable and cannot be made so; a copy in app storage can.
    let binary = data.join("dbdesk-sidecar");
    std::fs::create_dir_all(&data).map_err(|error| format!("create data dir: {error}"))?;
    std::fs::copy(&resource, &binary).map_err(|error| format!("copy sidecar: {error}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755))
            .map_err(|error| format!("chmod sidecar: {error}"))?;
    }

    Command::new(&binary)
        .env("DBDESK_PORT", PORT.to_string())
        .env("DBDESK_HOME", &data)
        .spawn()
        .map_err(|error| format!("spawn sidecar: {error}"))
}

/// Wait until the port answers, or give up after a few seconds and let the webview show the error.
fn wait_for_sidecar() -> bool {
    for _ in 0..60 {
        if std::net::TcpStream::connect(("127.0.0.1", PORT)).is_ok() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    false
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let builder = tauri::Builder::default().setup(|app| {
        match start_sidecar(app) {
            Ok(child) => {
                app.manage(Sidecar(Mutex::new(Some(child))));
                if !wait_for_sidecar() {
                    eprintln!("dbdesk: sidecar did not open port {PORT} in time");
                }
            }
            Err(error) => {
                // Recorded, not fatal: the window still opens and can say what went wrong.
                eprintln!("dbdesk: {error}");
                app.manage(Sidecar(Mutex::new(None)));
            }
        }
        if let Some(window) = app.get_webview_window("main") {
            let _ = window.eval(&format!("window.location.replace('http://127.0.0.1:{PORT}/')"));
        }
        Ok(())
    });

    let app = builder.build(tauri::generate_context!()).expect("error while building DB Desk Mobile");
    app.run(|handle, event| {
        if let RunEvent::Exit = event {
            // The sidecar is ours; leaving it behind would hold the port and keep the database connections open.
            if let Some(state) = handle.try_state::<Sidecar>() {
                if let Ok(mut guard) = state.0.lock() {
                    if let Some(child) = guard.as_mut() {
                        let _ = child.kill();
                    }
                }
            }
        }
    });
}
