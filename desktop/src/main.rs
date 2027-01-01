//! The Ferrocode desktop companion.
//!
//! A small launcher that runs the `ferrocoded` helper as a sidecar with
//! fixed arguments and shows what it is doing: a status window with the
//! pending browser requests, the helper's own words, a way to
//! reset pairing, and an honest quit. The window closing hides it; the
//! helper and its shells keep running. Nothing from outside — no hosted
//! editor, no arbitrary links — is ever loaded or acted on beyond
//! `ferrocode://open`, which does nothing but show this window.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::sync::Mutex;

use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, TrayIconBuilder, TrayIconEvent};
use tauri::{Emitter, Manager};
use tauri_plugin_autostart::ManagerExt as _;
use tauri_plugin_deep_link::DeepLinkExt;
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons};
use tauri_plugin_shell::process::CommandEvent::*;
use tauri_plugin_shell::ShellExt;

/// The helper sidecar, once it is running.
#[derive(Default)]
struct Child {
    handle: Option<tauri_plugin_shell::process::CommandChild>,
    generation: u64,
    quitting: bool,
    snapshot: Snapshot,
}
type Sidecar = Mutex<Child>;

#[derive(Default, Clone, serde::Serialize)]
struct Snapshot {
    running: bool,
    note: String,
    devices: Vec<serde_json::Value>,
    pending: std::collections::BTreeMap<String, serde_json::Value>,
}

#[tauri::command]
fn snapshot(app: tauri::AppHandle) -> Snapshot {
    app.state::<Sidecar>().lock().unwrap().snapshot.clone()
}

// The Windows URL handler can represent the empty path as a single
// root slash. Match the entire argument before parsing or normalizing it.
fn open_action(value: &str, windows: bool) -> bool {
    value == "ferrocode://open" || (windows && value == "ferrocode://open/")
}

fn valid_links(urls: &[tauri::Url]) -> bool {
    matches!(urls, [url] if open_action(url.as_str(), cfg!(windows)))
}

fn valid_args(args: &[String], windows: bool) -> bool {
    match args {
        [] => true,
        [arg] => arg == "--hidden" || open_action(arg, windows),
        _ => false,
    }
}

fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if !valid_args(&args, cfg!(windows)) {
        // Let an invoking launcher distinguish a rejected URI from a
        // successful hand-off to an already running instance.
        std::process::exit(2);
    }
    tauri::Builder::default()
        .manage(Sidecar::default())
        // A second launch focuses the first one: two launches, one
        // companion, one helper.
        .plugin(tauri_plugin_single_instance::init(|app, _argv, _cwd| {
            show_window(app);
        }))
        .plugin(tauri_plugin_shell::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_deep_link::init())
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            Some(vec!["--hidden"]),
        ))
        .invoke_handler(tauri::generate_handler![
            snapshot,
            revoke,
            retry_helper,
            set_start_at_login,
            starts_at_login,
            quit
        ])
        .setup(|app| {
            // The one thing a browser may ask of the companion: to show
            // it. Anything else in a ferrocode:// link is refused.
            let handle = app.app_handle().clone();
            app.deep_link().on_open_url(move |event| {
                if valid_links(&event.urls()) {
                    show_window(&handle);
                }
            });
            if app
                .deep_link()
                .get_current()?
                .as_deref()
                .is_some_and(|urls| !valid_links(urls))
            {
                app.handle().exit(0);
                return Ok(());
            }

            let window = app
                .get_webview_window("main")
                .expect("the status window is configured");
            // Closing the window hides it: the helper, its editors and
            // their shells are left running.
            let hide = window.clone();
            window.on_window_event(move |event| {
                if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                    api.prevent_close();
                    let _ = hide.hide();
                }
            });
            if !std::env::args().any(|arg| arg == "--hidden") {
                show_window(app.app_handle());
            }

            let show = MenuItem::with_id(app, "show", "Show Ferrocode", true, None::<&str>)?;
            let quit =
                MenuItem::with_id(app, "quit", "Quit (ends the helper)", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&show, &quit])?;
            TrayIconBuilder::with_id("companion")
                .icon(
                    app.default_window_icon()
                        .expect("an icon is bundled")
                        .clone(),
                )
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, event| match event.id.as_ref() {
                    "show" => show_window(app),
                    "quit" => quit_companion(app),
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        ..
                    } = event
                    {
                        show_window(tray.app_handle());
                    }
                })
                .build(app)?;

            if let Err(error) = spawn_helper(app.app_handle()) {
                app.state::<Sidecar>().lock().unwrap().snapshot.note = error;
            }
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("the companion runs")
        .run(|app, event| {
            // However the companion leaves — its Quit button, Cmd+Q, a
            // logout — the helper it started goes with it.
            if let tauri::RunEvent::ExitRequested {
                api, code: None, ..
            } = &event
            {
                api.prevent_exit();
                quit_companion(app);
            }
            if let tauri::RunEvent::Exit = event {
                if let Some(state) = app.try_state::<Sidecar>() {
                    if let Some(child) = state.lock().unwrap().handle.take() {
                        let _ = child.kill();
                    }
                }
            }
        });
}

/// One managed state, one child. A retry never kills running jobs.
fn spawn_helper(app: &tauri::AppHandle) -> Result<(), String> {
    let state = app.state::<Sidecar>();
    let mut current = state.lock().unwrap();
    if current.handle.is_some() {
        return Ok(());
    }
    let sidecar = app
        .shell()
        .sidecar("ferrocoded")
        .map_err(|e| e.to_string())?;
    let (mut rx, child) = sidecar.args(["serve"]).spawn().map_err(|e| e.to_string())?;
    current.generation += 1;
    let generation = current.generation;
    current.handle = Some(child);
    current.snapshot = Snapshot {
        running: true,
        note: "Starting…".into(),
        ..Default::default()
    };
    let _ = app.emit("helper-status", &current.snapshot);
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        while let Some(event) = rx.recv().await {
            let state = app.state::<Sidecar>();
            let mut current = state.lock().unwrap();
            if current.generation != generation {
                return;
            }
            match event {
                Stdout(bytes) => {
                    let line = String::from_utf8_lossy(&bytes);
                    let Some(json) = line.trim().strip_prefix("FERROCODE ") else {
                        continue;
                    };
                    let Ok(msg) = serde_json::from_str::<serde_json::Value>(json) else {
                        continue;
                    };
                    let snapshot = &mut current.snapshot;
                    if let Some(devices) = msg["devices"].as_array() {
                        snapshot.devices = devices.clone();
                        snapshot.note = "Ready to connect".into();
                    } else if let Some(id) = msg["request"].as_str() {
                        snapshot.pending.insert(id.to_owned(), msg.clone());
                        show_window(&app);
                    } else if let Some(id) = msg["finished"].as_str() {
                        snapshot.pending.remove(id);
                    } else if let Some(error) = msg["error"].as_str() {
                        snapshot.note = error.to_owned();
                    }
                }
                Stderr(bytes) => {
                    let _ = app.emit("helper-log", String::from_utf8_lossy(&bytes).as_ref());
                    continue;
                }
                Terminated(_) => {
                    current.handle.take();
                    if current.quitting {
                        drop(current);
                        app.exit(0);
                        return;
                    }
                    current.snapshot = Snapshot {
                        note: "Stopped. Check the log and retry.".into(),
                        ..Default::default()
                    };
                }
                Error(_) => current.snapshot.note = "Could not monitor helper".into(),
                _ => continue,
            }
            let _ = app.emit("helper-status", &current.snapshot);
        }
    });
    Ok(())
}

fn show_window(app: &tauri::AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}

/// Quitting ends the helper and with it every shell it is running, so it
/// is asked for first while anything is running.
fn quit_companion(app: &tauri::AppHandle) {
    let running = app
        .try_state::<Sidecar>()
        .map(|state| state.lock().unwrap().handle.is_some())
        .unwrap_or(false);
    if running {
        let owner = app.clone();
        app.dialog()
            .message(
                "Quitting ends the helper, and with it every shell it is running.\n\
                 Editors that reconnect later will be offered to start it again.",
            )
            .title("Quit Ferrocode?")
            .buttons(MessageDialogButtons::OkCancelCustom(
                "Quit".into(),
                "Keep it running".into(),
            ))
            .show(move |confirmed| {
                if !confirmed {
                    return;
                }
                let state = owner.state::<Sidecar>();
                let mut current = state.lock().unwrap();
                if current.quitting {
                    return;
                }
                current.quitting = true;
                let stopping = current
                    .handle
                    .as_mut()
                    .is_some_and(|child| child.write(b"shutdown\n").is_ok());
                drop(current);
                if !stopping {
                    owner.exit(0);
                    return;
                }
                // Give the helper time to save sync metadata and unmount. The
                // Exit handler is a final fallback if shutdown stalls.
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_secs(12));
                    owner.exit(0);
                });
            });
    } else {
        app.exit(0);
    }
}

#[tauri::command]
fn revoke(app: tauri::AppHandle, id: String) -> Result<(), String> {
    if id != "all" && !(id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit())) {
        return Err("Invalid browser".into());
    }
    let state = app.state::<Sidecar>();
    let mut current = state.lock().unwrap();
    let child = current.handle.as_mut().ok_or("Start the helper first")?;
    child
        .write(format!("revoke {id}\n").as_bytes())
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn retry_helper(app: tauri::AppHandle) -> Result<(), String> {
    spawn_helper(&app)
}

#[tauri::command]
fn set_start_at_login(app: tauri::AppHandle, enable: bool) -> Result<(), String> {
    let autostart = app.autolaunch();
    if enable {
        autostart.enable().map_err(|e| e.to_string())
    } else {
        autostart.disable().map_err(|e| e.to_string())
    }
}

#[tauri::command]
fn starts_at_login(app: tauri::AppHandle) -> bool {
    app.autolaunch().is_enabled().unwrap_or(false)
}

#[tauri::command]
fn quit(app: tauri::AppHandle) {
    quit_companion(&app);
}

#[cfg(test)]
mod tests {
    #[test]
    fn allow_only_one_bare_action() {
        let valid = tauri::Url::parse("ferrocode://open").unwrap();
        assert!(super::valid_links(std::slice::from_ref(&valid)));
        assert!(!super::valid_links(&[valid.clone(), valid]));
        let root = tauri::Url::parse("ferrocode://open/").unwrap();
        assert_eq!(super::valid_links(&[root]), cfg!(windows));
        assert!(super::valid_args(&["ferrocode://open/".into()], true));
        assert!(!super::valid_args(&["ferrocode://open/".into()], false));
        for s in [
            "ferrocode://open//",
            "ferrocode://open/?token=x",
            "ferrocode://open/#x",
            "ferrocode://open?token=x",
            "ferrocode://open#x",
            "ferrocode://open/command",
            "https://open",
        ] {
            assert!(!super::valid_links(&[tauri::Url::parse(s).unwrap()]));
            assert!(!super::valid_args(&[s.into()], true));
        }
        for windows in [false, true] {
            assert!(super::valid_args(&["ferrocode://open".into()], windows));
            assert!(super::valid_args(&["--hidden".into()], windows));
            assert!(!super::valid_args(&["ferrocode://open/..".into()], windows));
            assert!(!super::valid_args(
                &["ferrocode://open".into(), "--hidden".into()],
                windows
            ));
        }
    }
}
