#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::thread;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tauri::menu::{MenuBuilder, MenuItemBuilder, PredefinedMenuItem, SubmenuBuilder};
use tauri::{AppHandle, Emitter, Manager, RunEvent, WebviewUrl, WebviewWindow, WebviewWindowBuilder};

struct Server(Mutex<Option<Child>>);

/// How many connections the window currently has open. The red traffic light is not "quit" while there are
/// any: it drops them and returns to the connection list, the way TablePlus does, so the next visit is clean.
struct OpenConnections(AtomicUsize);

#[tauri::command]
fn dbdesk_set_open_connections(count: usize, state: tauri::State<OpenConnections>) {
    state.0.store(count, Ordering::Relaxed);
}

#[derive(Serialize, Deserialize)]
struct WindowState {
    width: u32,
    height: u32,
    x: i32,
    y: i32,
}

fn window_state_path(home: &Path) -> PathBuf {
    home.join("window.json")
}

fn load_window_state(home: &Path) -> Option<WindowState> {
    let text = std::fs::read_to_string(window_state_path(home)).ok()?;
    let state: WindowState = serde_json::from_str(&text).ok()?;
    if state.width < 900
        || state.height < 600
        || state.width > 10000
        || state.height > 10000
    {
        return None;
    }
    Some(state)
}

fn save_window_state(home: &Path, window: &WebviewWindow) {
    let (Ok(size), Ok(position)) = (window.inner_size(), window.outer_position()) else {
        return;
    };
    if size.width < 900 || size.height < 600 {
        return;
    }
    let state = WindowState {
        width: size.width,
        height: size.height,
        x: position.x,
        y: position.y,
    };
    let Ok(text) = serde_json::to_string_pretty(&state) else {
        return;
    };
    let path = window_state_path(home);
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, text).is_ok() {
        let _ = std::fs::rename(tmp, path);
    }
}

fn state_is_visible(app: &AppHandle, state: &WindowState) -> bool {
    let Ok(monitors) = app.available_monitors() else {
        return true;
    };
    if monitors.is_empty() {
        return true;
    }
    monitors.iter().any(|monitor| {
        let position = monitor.position();
        let size = monitor.size();
        let overlaps_x = state.x < position.x + size.width as i32
            && state.x + state.width as i32 > position.x;
        let overlaps_y = state.y < position.y + size.height as i32
            && state.y + state.height as i32 > position.y;
        overlaps_x && overlaps_y
    })
}

/// Escape a value for an AppleScript double-quoted string.
fn applescript_quote(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\r', " ")
        .replace('\n', " ")
}

/// Deliver a notification through `osascript`.
///
/// macOS rejects `UNUserNotificationCenter` authorization for ad-hoc signed
/// apps (no Developer ID), and the Tauri plugin reports success even when the
/// delivery is dropped. AppleScript posts through System Events and still works
/// for ad-hoc builds; the banner is attributed to Script Editor.
#[tauri::command]
fn native_notify(title: String, body: String) -> Result<String, String> {
    #[cfg(target_os = "macos")]
    {
        let script = format!(
            "display notification \"{}\" with title \"{}\"",
            applescript_quote(&body),
            applescript_quote(&title)
        );
        let output = Command::new("/usr/bin/osascript")
            .arg("-e")
            .arg(script)
            .output()
            .map_err(|err| format!("osascript could not run: {err}"))?;
        if !output.status.success() {
            let detail = String::from_utf8_lossy(&output.stderr).trim().to_string();
            return Err(if detail.is_empty() {
                "osascript failed".to_string()
            } else {
                detail
            });
        }
        Ok("osascript".to_string())
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (title, body);
        Err("native_notify is macOS-only".to_string())
    }
}


/// Best-effort notification diagnostics for the Settings panel.
#[tauri::command]
fn notification_diagnostics() -> serde_json::Value {
    let exe = std::env::current_exe().ok();
    let app = exe.as_ref().and_then(|path| {
        path.ancestors()
            .find(|item| item.extension().map(|ext| ext == "app").unwrap_or(false))
            .map(|item| item.to_path_buf())
    });
    let path = app
        .as_ref()
        .map(|item| item.display().to_string())
        .unwrap_or_default();
    let translocated = path.contains("/AppTranslocation/");
    let in_applications = path.starts_with("/Applications");

    let mut signature_ok = false;
    let mut signature_error = String::new();
    let mut signature = "unknown".to_string();
    let mut hardened = false;
    #[cfg(target_os = "macos")]
    {
      if let Some(bundle) = &app {
        if let Ok(output) = Command::new("/usr/bin/codesign")
            .args(["--verify", "--deep", "--strict"])
            .arg(bundle)
            .output()
        {
            signature_ok = output.status.success();
            signature_error = String::from_utf8_lossy(&output.stderr).trim().to_string();
        }
        if let Ok(output) = Command::new("/usr/bin/codesign")
            .args(["-dv", "--verbose=2"])
            .arg(bundle)
            .output()
        {
            let text = String::from_utf8_lossy(&output.stderr).to_string();
            hardened = text.contains("runtime");
            if text.contains("Signature=adhoc") {
                signature = "ad-hoc".to_string();
            } else if let Some(line) = text.lines().find(|line| line.starts_with("Authority=")) {
                signature = line.trim_start_matches("Authority=").to_string();
            }
        }
      }
    }

    let mut registered = "unknown".to_string();
    #[cfg(target_os = "macos")]
    {
      if let Ok(home) = std::env::var("HOME") {
        let prefs = format!("{home}/Library/Preferences/com.apple.ncprefs.plist");
        if Path::new(&prefs).exists() {
            if let Ok(output) = Command::new("/usr/bin/plutil")
                .args(["-p", &prefs])
                .output()
            {
                let text = String::from_utf8_lossy(&output.stdout).to_string();
                if !text.is_empty() {
                    registered = if text.contains("com.wzul.dbdesk") {
                        "found".to_string()
                    } else {
                        "missing".to_string()
                    };
                }
            }
        }
      }
    }

    serde_json::json!({
        "path": path,
        "in_applications": in_applications,
        "translocated": translocated,
        "signature": signature,
        "signature_ok": signature_ok,
        "signature_error": signature_error,
        "hardened_runtime": hardened,
        "registered": registered,
    })
}

/// Open System Settings → Notifications (best effort).
#[tauri::command]
fn open_notification_settings() -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        Command::new("/usr/bin/open")
            .arg("x-apple.systempreferences:com.apple.Notifications-Settings.extension")
            .status()
            .map_err(|err| format!("could not open System Settings: {err}"))?;
        Ok(())
    }
    #[cfg(not(target_os = "macos"))]
    {
        Err("only available on macOS".to_string())
    }
}

fn binary_name() -> &'static str {
    if cfg!(windows) {
        "dbdesk-server.exe"
    } else {
        "dbdesk-server"
    }
}

fn user_home() -> PathBuf {
    std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|_| std::env::temp_dir())
}

/// Same default as `backend/app.py` so both launch paths share one data dir.
fn default_home() -> PathBuf {
    if cfg!(target_os = "macos") {
        user_home().join("Library/Application Support/DB Desk")
    } else if cfg!(windows) {
        std::env::var("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|_| user_home())
            .join("DB Desk")
    } else {
        std::env::var("XDG_DATA_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|_| user_home().join(".local/share"))
            .join("dbdesk")
    }
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .and_then(|listener| listener.local_addr())
        .map(|address| address.port())
        .unwrap_or(8765)
}

/// Walk up from `start` looking for `backend/app.py` (development checkouts).
fn find_dev_server(start: &Path) -> Option<PathBuf> {
    let mut current = Some(start);
    for _ in 0..8 {
        let dir = current?;
        let candidate = dir.join("backend").join("app.py");
        if candidate.is_file() {
            return Some(candidate);
        }
        current = dir.parent();
    }
    None
}

#[cfg(unix)]
fn ensure_exec(path: &Path) {
    use std::os::unix::fs::PermissionsExt;

    if let Ok(metadata) = std::fs::metadata(path) {
        let mut permissions = metadata.permissions();
        let mode = permissions.mode();
        if mode & 0o111 == 0 {
            permissions.set_mode(mode | 0o755);
            let _ = std::fs::set_permissions(path, permissions);
        }
    }
}

#[cfg(not(unix))]
fn ensure_exec(_path: &Path) {}

fn sidecar_candidates(app: &AppHandle) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(dir) = app.path().resource_dir() {
        candidates.push(
            dir.join("sidecar")
                .join("dbdesk-server")
                .join(binary_name()),
        );
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(
                dir.join("sidecar")
                    .join("dbdesk-server")
                    .join(binary_name()),
            );
            candidates.push(dir.join(binary_name()));
        }
    }
    candidates
}

fn spawn_server(app: &AppHandle, port: u16, home: &Path) -> Child {
    if let Ok(explicit) = std::env::var("DBDESK_SERVER") {
        let path = PathBuf::from(explicit);
        ensure_exec(&path);
        return Command::new(&path)
            .env("PORT", port.to_string())
            .env("HOST", "127.0.0.1")
            .env("DBDESK_HOME", home)
            .env("DBDESK_NO_BROWSER", "1")
            .spawn()
            .unwrap_or_else(|error| panic!("could not start {}: {error}", path.display()));
    }

    for candidate in sidecar_candidates(app) {
        if candidate.is_file() {
            ensure_exec(&candidate);
            return Command::new(&candidate)
                .env("PORT", port.to_string())
                .env("HOST", "127.0.0.1")
                .env("DBDESK_HOME", home)
                .env("DBDESK_NO_BROWSER", "1")
                .spawn()
                .unwrap_or_else(|error| {
                    panic!("could not start {}: {error}", candidate.display())
                });
        }
    }

    let exe = std::env::current_exe().unwrap_or_default();
    let exe_dir = exe.parent().map(Path::to_path_buf).unwrap_or_default();
    let app_py = std::env::var("DBDESK_APP")
        .ok()
        .map(PathBuf::from)
        .or_else(|| find_dev_server(&exe_dir))
        .or_else(|| find_dev_server(&std::env::current_dir().unwrap_or_default()))
        .expect("bundled sidecar missing and backend/app.py not found (set DBDESK_APP)");
    let python = std::env::var("DBDESK_PYTHON").unwrap_or_else(|_| "python3".to_string());
    Command::new(&python)
        .arg(&app_py)
        .env("PORT", port.to_string())
        .env("HOST", "127.0.0.1")
        .env("DBDESK_HOME", home)
        .env("DBDESK_NO_BROWSER", "1")
        .spawn()
        .unwrap_or_else(|error| panic!("could not run {python} {}: {error}", app_py.display()))
}

fn wait_for_port(port: u16, attempts: u32) -> bool {
    for _ in 0..attempts {
        match TcpStream::connect(("127.0.0.1", port)) {
            Ok(_) => return true,
            Err(_) => thread::sleep(Duration::from_millis(100)),
        }
    }
    false
}

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_process::init())
        .invoke_handler(tauri::generate_handler![
            native_notify,
            notification_diagnostics,
            open_notification_settings,
            dbdesk_set_open_connections
        ])
        .setup(|app| {
            let home = std::env::var("DBDESK_HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|_| default_home());
            std::fs::create_dir_all(&home).ok();
            app.manage(Server(Mutex::new(None)));
            app.manage(OpenConnections(AtomicUsize::new(0)));

            // Cmd+W belongs to the active tab, not the window. The system menu normally owns that key
            // equivalent, so replace the default menu item with one that tells the window to close a tab.
            #[cfg(target_os = "macos")]
            {
                let close_tab = MenuItemBuilder::with_id("dbdesk-close-tab", "Close Tab")
                    .accelerator("CmdOrCtrl+W")
                    .build(app)?;
                let quit = PredefinedMenuItem::quit(app, None)?;
                let app_menu = SubmenuBuilder::new(app, "DB Desk")
                    .item(&quit)
                    .build()?;
                let edit_menu = SubmenuBuilder::new(app, "Edit")
                    .item(&PredefinedMenuItem::undo(app, None)?)
                    .item(&PredefinedMenuItem::redo(app, None)?)
                    .separator()
                    .item(&PredefinedMenuItem::cut(app, None)?)
                    .item(&PredefinedMenuItem::copy(app, None)?)
                    .item(&PredefinedMenuItem::paste(app, None)?)
                    .item(&PredefinedMenuItem::select_all(app, None)?)
                    .build()?;
                let file_menu = SubmenuBuilder::new(app, "File")
                    .item(&close_tab)
                    .build()?;
                let menu = MenuBuilder::new(app)
                    .items(&[&app_menu, &edit_menu, &file_menu])
                    .build()?;
                app.set_menu(menu)?;
                app.on_menu_event(|app, event| {
                    if event.id() == "dbdesk-close-tab" {
                        let _ = app.emit("dbdesk-close-tab", ());
                    }
                });
            }

            // Show the splash immediately, then start the sidecar off-thread and
            // navigate the same window once it accepts connections.
            let _window = WebviewWindowBuilder::new(
                app,
                "main",
                WebviewUrl::App("splash.html".into()),
            )
            .title("DB Desk")
            .inner_size(1280.0, 820.0)
            .min_inner_size(900.0, 600.0)
            .build()?;
            if let Some(state) = load_window_state(&home) {
                if state_is_visible(app.handle(), &state) {
                    let _ = _window.set_size(tauri::PhysicalSize::new(state.width, state.height));
                    let _ = _window.set_position(tauri::PhysicalPosition::new(state.x, state.y));
                }
            }
            {
                let handle = app.handle().clone();
                let home_events = home.clone();
                let counter = app.handle().clone();
                _window.on_window_event(move |event| {
                    if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                        // With a connection open, the red button means "close all connections", not "quit":
                        // the window stays, the launcher comes back, and it comes back without a resume.
                        #[cfg(target_os = "macos")]
                        {
                            let open = counter.state::<OpenConnections>().0.load(Ordering::Relaxed);
                            if open > 0 {
                                api.prevent_close();
                                if let Some(window) = counter.get_webview_window("main") {
                                    let _ = window.emit("dbdesk-close-all", ());
                                }
                                return;
                            }
                        }
                        if let Some(window) = handle.get_webview_window("main") {
                            save_window_state(&home_events, &window);
                        }
                    }
                });
            }

            let handle = app.handle().clone();
            let home = home.clone();
            let port = free_port();
            thread::spawn(move || {
                let child = spawn_server(&handle, port, &home);
                if let Some(state) = handle.try_state::<Server>() {
                    if let Ok(mut guard) = state.0.lock() {
                        *guard = Some(child);
                    }
                }
                let ready = wait_for_port(port, 150);
                if let Some(window) = handle.get_webview_window("main") {
                    if ready {
                        let url = format!("http://127.0.0.1:{port}");
                        if let Ok(parsed) = url.parse() {
                            let _ = window.navigate(parsed);
                        }
                    } else {
                        let _ = window.eval(
                            "document.querySelector('.hint').textContent = \
                             'Could not start the local engine. Check Console and retry.';",
                        );
                    }
                }
            });

            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building DB Desk")
        .run(|app, event| {
            if matches!(&event, RunEvent::ExitRequested { .. } | RunEvent::Exit) {
                let home = std::env::var("DBDESK_HOME")
                    .map(PathBuf::from)
                    .unwrap_or_else(|_| default_home());
                if let Some(window) = app.get_webview_window("main") {
                    save_window_state(&home, &window);
                }
            }
            if let RunEvent::Exit = event {
                if let Some(state) = app.try_state::<Server>() {
                    if let Ok(mut guard) = state.0.lock() {
                        if let Some(mut child) = guard.take() {
                            let _ = child.kill();
                            let _ = child.wait();
                        }
                    }
                }
            }
        });
}
