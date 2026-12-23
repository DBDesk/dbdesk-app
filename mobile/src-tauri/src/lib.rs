//! DB Desk Mobile — the same sidecar the desktop runs, bundled inside the APK.
//!
//! The phone carries its own backend: the Rust sidecar is packaged as a resource, copied into the app's data
//! directory at launch, given the execute bit, and started on a loopback port. The webview then loads
//! `http://127.0.0.1:<port>/` — the same UI the desktop shows, talking to the same JSON. No server is needed
//! anywhere, and credentials never leave the device.
//!
//! Two engines are not in this build (DuckDB: its C++ engine would add 60-100 MB to the APK; Oracle: Instant Client
//! has no Android build). Their connections are listed and refused with a sentence, which the sidecar already does.

use tauri::{Manager, RunEvent};

/// Loopback port the sidecar listens on. Fixed so the webview URL is known before the server answers.
const PORT: u16 = 8975;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let builder = tauri::Builder::default().plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_notification::init()).setup(|app| {
        let data = app.path().app_data_dir().map_err(|error| format!("app data dir: {error}"))?;
        std::fs::create_dir_all(&data).map_err(|error| format!("create data dir: {error}"))?;
        // The sidecar reads DBDESK_HOME; on a phone that is the only place it may write.
        std::env::set_var("DBDESK_HOME", &data);
        // No xdg-open on Android, and a browser it cannot start would leave OAuth waiting forever: the page asks
        // the shell to open the authorization URL instead (opener plugin → system browser intent).
        std::env::set_var("DBDESK_NO_BROWSER", "1");

        // Android forbids executing a binary from app storage, so the backend runs inside this process — the same
        // library the desktop binary is built from. No copy, no chmod, no exec, no SELinux to argue with.
        tauri::async_runtime::spawn(async move {
            if let Err(error) = dbdesk_sidecar::serve(PORT).await {
                eprintln!("dbdesk: sidecar: {error}");
            }
        });

        // Wait a moment for the listener, then let the page load it.
        for _ in 0..60 {
            if std::net::TcpStream::connect(("127.0.0.1", PORT)).is_ok() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        if let Some(window) = app.get_webview_window("main") {
            let _ = window.eval(&format!("window.location.replace('http://127.0.0.1:{PORT}/')"));
        }
        Ok(())
    });

    let app = builder.build(tauri::generate_context!()).expect("error while building DB Desk Mobile");
    // The server dies with the process; nothing is left holding the port.
    app.run(|_handle, _event| {});
}
