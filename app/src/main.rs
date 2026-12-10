//! Subtle's shell: the window, the tray, one running copy, starting with the
//! computer, and the installer. Everything else is the core (`subtle-core
//! --core`, the Python app packaged by PyInstaller), started here as a child:
//! its stdout tells the shell where its UI is served and what changes
//! ("ready", "status", "settings", "error", "show" JSON lines), its stdin takes
//! the shell's commands ({"call": "toggle_meeting"}, {"call": "quit"}). The
//! window shows the page the core serves on 127.0.0.1. Updates: update.rs.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::webview::Color;
use tauri::{AppHandle, Manager, RunEvent, WebviewUrl, WebviewWindowBuilder, WindowEvent, Wry};
use tauri_plugin_autostart::ManagerExt;
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};

#[cfg(target_os = "macos")]
mod capture;
mod pill;
mod update;

/// Saving a meeting at Quit takes seconds: wait this long for the core.
const QUIT_WAIT: Duration = Duration::from_secs(120);
/// The core's last lines on stderr, kept to say why it did not start.
const ERROR_LINES: usize = 30;

#[derive(Default)]
struct Shell {
    stdin: Mutex<Option<ChildStdin>>,
    child: Mutex<Option<Child>>,
    /// One stop at a time: Quit and the updater may both stop the core, and
    /// neither goes on before it has exited.
    stopping: Mutex<()>,
    /// What the core wrote to stderr before its log took over (a traceback when
    /// it could not start).
    errors: Mutex<VecDeque<String>>,
    settings: Mutex<Value>,
    log: Mutex<String>,
    recording: AtomicBool,
    meeting: Mutex<Option<MenuItem<Wry>>>,
    /// The core is stopping, or stopped, on purpose: its going away is no failure.
    quitting: AtomicBool,
    /// The user asked to quit: an update must not start the app again.
    quit_asked: AtomicBool,
    /// The answer to {"call": "idle", "id"} goes here, for that id only (update.rs).
    idle: Mutex<Option<(u64, tokio::sync::oneshot::Sender<bool>)>>,
    asks: AtomicU64,
    /// Check for an update now, not at the next hour (Settings, "Check now").
    check_now: tokio::sync::Notify,
}

fn main() {
    let context = tauri::generate_context!();
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        // The AppImage's MCP server: its core has no path of its own that lasts.
        #[cfg(unix)]
        Some("mcp") => {
            use std::os::unix::process::CommandExt;
            let dir = tauri::utils::platform::resource_dir(context.package_info(), &tauri::Env::default());
            let error = match dir {
                Ok(dir) => core_in(&dir).arg("mcp").exec().to_string(),
                Err(e) => e.to_string(),
            };
            eprintln!("{error}");
            std::process::exit(1);
        }
        _ => {}
    }
    // "Subtle", the name run.cmd's Run entry had: enabling replaces that one.
    let autostart = tauri_plugin_autostart::Builder::new().app_name("Subtle").args(["--hidden"]);
    #[cfg(target_os = "macos")]
    let autostart = autostart.macos_launcher(tauri_plugin_autostart::MacosLauncher::LaunchAgent);
    let app = tauri::Builder::default()
        // First: a second launch only shows this one's window, or is a shortcut of the
        // user's desktop (Wayland, where Subtle cannot have hotkeys of its own).
        .plugin(tauri_plugin_single_instance::init(|app, args, _cwd| match args.get(1).map(String::as_str) {
            Some("--dictate") => send(app, json!({"call": "toggle_dictation"})),
            Some("--meeting") => send(app, json!({"call": "toggle_meeting"})),
            _ => show(app),
        }))
        .plugin(tauri_plugin_dialog::init())
        .plugin(autostart.build())
        .plugin(tauri_plugin_updater::Builder::new().pubkey(update::PUBKEY.trim()).build())
        .manage(Shell::default())
        .setup(|app| {
            let handle = app.handle().clone();
            match start_core(&handle) {
                Ok((stdout, errors)) => {
                    let hidden = std::env::args().any(|a| a == "--hidden");
                    std::thread::spawn(move || read_core(handle, stdout, errors, hidden));
                }
                Err(e) => {
                    std::thread::spawn(move || did_not_start(&handle, &format!("Subtle's core could not be started: {e}")));
                }
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let app = window.app_handle();
                if app.tray_by_id("subtle").is_some() {
                    let _ = window.hide(); // it keeps running in the tray
                } else {
                    quit(app);
                }
            }
        })
        .build(context)
        .expect("Subtle could not start");
    app.run(|_app, event| {
        #[cfg(target_os = "macos")]
        if let RunEvent::Reopen { .. } = event {
            return show(_app); // a click on its icon in the Dock
        }
        // The window is hidden, never closed, so this is a quit the shell did not
        // ask for (the OS signing out): only `app.exit` ends the shell.
        if let RunEvent::ExitRequested { code: None, api, .. } = event {
            api.prevent_exit();
        }
    });
}

/// The packaged core.
fn core_in(resources: &Path) -> Command {
    let name = if cfg!(windows) { "subtle-core.exe" } else { "subtle-core" };
    let mut command = Command::new(resources.join("core").join(name));
    // An AppImage's libraries are for the window: the core would give them to the graphics
    // driver, which needs the system's.
    let appdir = if cfg!(target_os = "linux") { std::env::var_os("APPDIR") } else { None };
    if let (Some(appdir), Ok(paths)) = (appdir, std::env::var("LD_LIBRARY_PATH")) {
        let rest: Vec<&str> = paths.split(':').filter(|p| !p.is_empty() && !Path::new(p).starts_with(&appdir)).collect();
        command.env("LD_LIBRARY_PATH", rest.join(":"));
    }
    command
}

/// The core's command: the packaged one next to the shell, or `SUBTLE_CORE`
/// (development: "python -P -m subtle").
fn start_core(app: &AppHandle) -> Result<(ChildStdout, JoinHandle<()>), String> {
    // Not in a Mac's finished app: what it starts has the permissions it was given (the mic).
    let other = if cfg!(all(target_os = "macos", not(debug_assertions))) { None } else { std::env::var("SUBTLE_CORE").ok() };
    let mut command = match other {
        Some(line) => {
            let mut parts = line.split_whitespace();
            let mut c = Command::new(parts.next().ok_or("SUBTLE_CORE is empty")?);
            c.args(parts);
            c
        }
        None => {
            let dir = app.path().resource_dir().map_err(|e| e.to_string())?;
            core_in(&dir)
        }
    };
    // What a desktop's shortcut runs. An AppImage's own path, not that of its contents, which
    // are there only while it runs.
    #[cfg(target_os = "linux")]
    if let Some(shell) = std::env::var_os("APPIMAGE").or_else(|| std::env::current_exe().ok().map(Into::into)) {
        command.env("SUBTLE_SHELL", shell);
    }
    command.arg("--core").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW: it is a console program
    }
    let mut child = command.spawn().map_err(|e| e.to_string())?;
    let stdout = child.stdout.take().ok_or("no pipe from the core")?;
    let stderr = child.stderr.take().ok_or("no pipe from the core")?;
    let handle = app.clone();
    let errors = std::thread::spawn(move || keep_errors(&handle, stderr));
    let shell = app.state::<Shell>();
    *shell.stdin.lock().unwrap() = child.stdin.take();
    *shell.child.lock().unwrap() = Some(child);
    Ok((stdout, errors))
}

fn keep_errors(app: &AppHandle, stderr: ChildStderr) {
    let shell = app.state::<Shell>();
    let mut reader = BufReader::new(stderr);
    let mut line = Vec::new();
    while matches!(reader.read_until(b'\n', &mut line), Ok(n) if n > 0) {
        let mut errors = shell.errors.lock().unwrap();
        if errors.len() == ERROR_LINES {
            errors.pop_front();
        }
        errors.push_back(String::from_utf8_lossy(&line).trim_end().to_string());
        line.clear();
    }
}

/// The core's messages, until it exits.
fn read_core(app: AppHandle, stdout: ChildStdout, errors: JoinHandle<()>, hidden: bool) {
    let shell = app.state::<Shell>();
    let mut ready = false;
    let mut reader = BufReader::new(stdout);
    let mut bytes = Vec::new();
    // Lossy: a stray byte that is not UTF-8 is no reason to take a healthy core for dead.
    while matches!(reader.read_until(b'\n', &mut bytes), Ok(n) if n > 0) {
        let message = serde_json::from_str::<Value>(String::from_utf8_lossy(&bytes).trim());
        bytes.clear();
        let Ok(message) = message else { continue };
        match message["type"].as_str() {
            Some("ready") => {
                ready = true;
                on_ready(&app, &message, hidden);
            }
            Some("status") => on_status(&app, &message),
            Some("settings") => on_settings(&app, &message),
            Some("idle") => {
                let mut asked = shell.idle.lock().unwrap();
                if asked.as_ref().is_some_and(|(id, _)| message["id"].as_u64() == Some(*id)) {
                    if let Some((_, answer)) = asked.take() {
                        let _ = answer.send(message["idle"].as_bool().unwrap_or(false));
                    }
                }
            }
            #[cfg(target_os = "macos")]
            Some("sound") => {
                if let Some(core) = shell.child.lock().unwrap().as_ref() {
                    capture::answer(core.id(), message);
                }
            }
            Some("pill") => pill::show(&app, message),
            Some("show") => show(&app), // another launch (run.cmd) asked for the window
            Some("check_updates") => shell.check_now.notify_one(),
            Some("error") => {
                let why = format!("Subtle could not start: {}", message["message"].as_str().unwrap_or(""));
                // In use (another Subtle, files held open): the user can act; an update would not help.
                return if message["kind"] == "in_use" { fail(&app, &why) } else { did_not_start(&app, &why) };
            }
            _ => {}
        }
    }
    if shell.quitting.load(Ordering::SeqCst) {
        return;
    }
    if ready {
        let log = shell.log.lock().unwrap().clone();
        return fail(&app, &format!("Subtle stopped unexpectedly.\n\nDetails: {log}"));
    }
    let deadline = Instant::now() + Duration::from_secs(2); // the rest of its stderr
    while !errors.is_finished() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    let errors = shell.errors.lock().unwrap().iter().cloned().collect::<Vec<_>>().join("\n");
    did_not_start(&app, &format!("Subtle's core did not start.\n\n{errors}"));
}

/// The core did not start: say why, and when there is a newer version (this one
/// may be broken, that one may mend it), offer to install it. Then end.
fn did_not_start(app: &AppHandle, why: &str) {
    app.state::<Shell>().quitting.store(true, Ordering::SeqCst);
    let Some(update) = tauri::async_runtime::block_on(update::newer(app)) else {
        return fail(app, why);
    };
    let offer = format!("{why}\n\nSubtle {} is out and may fix this. Install it now?", update.version);
    let install = app
        .dialog()
        .message(offer)
        .title("Subtle")
        .kind(MessageDialogKind::Error)
        .buttons(MessageDialogButtons::OkCancelCustom("Install".into(), "Quit".into()))
        .blocking_show();
    if !install {
        return end(app);
    }
    let error = tauri::async_runtime::block_on(update::install_now(app, update));
    fail(app, &format!("{why}\n\nThe update could not be installed: {error}"));
}

fn on_ready(app: &AppHandle, message: &Value, hidden: bool) {
    let shell = app.state::<Shell>();
    *shell.settings.lock().unwrap() = message["settings"].clone();
    *shell.log.lock().unwrap() = message["log"].as_str().unwrap_or("").to_string();
    let Some(url) = message["url"].as_str().and_then(|u| u.parse().ok()) else {
        return fail(app, "Subtle's core gave no address for its window.");
    };
    shell.recording.store(message["status"]["recording"].as_bool().unwrap_or(false), Ordering::SeqCst);
    // Never hidden without a tray: there would be no way back to it.
    let visible = !(setting(app, "tray", true) && (hidden || setting(app, "start_hidden", false)));
    let built = WebviewWindowBuilder::new(app, "main", WebviewUrl::External(url))
        .title("Subtle")
        .inner_size(1200.0, 780.0)
        .min_inner_size(720.0, 480.0)
        .background_color(Color(0x18, 0x1a, 0x1e, 0xff)) // --bg
        .always_on_top(setting(app, "on_top", false))
        .visible(visible)
        .build();
    if let Err(e) = built {
        return fail(app, &format!("Subtle's window could not open: {e}"));
    }
    sync_tray(app);
    sync_autostart(app);
    update::start(app);
}

/// The tray icon as the settings say: built, or removed, when they change.
fn sync_tray(app: &AppHandle) {
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        let wanted = setting(&handle, "tray", true);
        let there = handle.tray_by_id("subtle").is_some();
        if wanted && !there {
            if let Err(e) = build_tray(&handle) {
                eprintln!("tray: {e}");
                show(&handle); // it may have started hidden: no way back to it otherwise
            }
        } else if !wanted && there {
            handle.remove_tray_by_id("subtle");
            *handle.state::<Shell>().meeting.lock().unwrap() = None;
        }
    });
}

fn build_tray(app: &AppHandle) -> tauri::Result<()> {
    let recording = app.state::<Shell>().recording.load(Ordering::SeqCst);
    let open = MenuItem::with_id(app, "open", "Open Subtle", true, None::<&str>)?;
    let meeting = MenuItem::with_id(app, "meeting", meeting_label(recording), true, None::<&str>)?;
    let quit_item = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&open, &meeting, &PredefinedMenuItem::separator(app)?, &quit_item])?;
    *app.state::<Shell>().meeting.lock().unwrap() = Some(meeting);
    let mut tray = TrayIconBuilder::with_id("subtle")
        .tooltip("Subtle")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id().as_ref() {
            "open" => show(app),
            "meeting" => send(app, json!({"call": "toggle_meeting"})),
            "quit" => quit(app),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = event {
                show(tray.app_handle());
            }
        });
    if let Some(icon) = app.default_window_icon() {
        tray = tray.icon(icon.clone());
    }
    tray.build(app)?;
    Ok(())
}

fn meeting_label(recording: bool) -> &'static str {
    if recording {
        "Stop meeting"
    } else {
        "Start meeting"
    }
}

fn on_status(app: &AppHandle, status: &Value) {
    let shell = app.state::<Shell>();
    let recording = status["recording"].as_bool().unwrap_or(false);
    shell.recording.store(recording, Ordering::SeqCst);
    // Not under the lock: set_text waits for the main thread, which may be waiting
    // for this lock (sync_tray).
    let item = shell.meeting.lock().unwrap().clone();
    if let Some(item) = item {
        let _ = item.set_text(meeting_label(recording));
    }
}

fn on_settings(app: &AppHandle, settings: &Value) {
    *app.state::<Shell>().settings.lock().unwrap() = settings.clone();
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.set_always_on_top(setting(app, "on_top", false));
    }
    sync_tray(app);
    sync_autostart(app);
}

/// Start with the computer as the settings say (the core leaves it to the shell).
/// Enabling always writes the entry: on Windows `is_enabled` only sees that one
/// named "Subtle" exists, and run.cmd's (the app before the installer) has that name.
fn sync_autostart(app: &AppHandle) {
    let autostart = app.autolaunch();
    let done = if setting(app, "autostart", false) {
        autostart.enable()
    } else if autostart.is_enabled().unwrap_or(true) {
        autostart.disable()
    } else {
        Ok(())
    };
    if let Err(e) = done {
        eprintln!("autostart: {e}");
    }
}

fn setting(app: &AppHandle, key: &str, default: bool) -> bool {
    app.state::<Shell>().settings.lock().unwrap()[key].as_bool().unwrap_or(default)
}

fn show(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}

fn send(app: &AppHandle, command: Value) {
    if let Some(stdin) = app.state::<Shell>().stdin.lock().unwrap().as_mut() {
        let _ = writeln!(stdin, "{command}").and_then(|_| stdin.flush());
    }
}

/// Quit: the core saves a running meeting first, then the shell ends.
fn quit(app: &AppHandle) {
    if app.state::<Shell>().quit_asked.swap(true, Ordering::SeqCst) {
        return;
    }
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.hide();
    }
    let app = app.clone();
    std::thread::spawn(move || {
        stop_core(&app);
        app.exit(0);
    });
}

/// Ask the core to quit and wait until it has (blocking): it saves a running
/// meeting first. Its going away is then no failure.
fn stop_core(app: &AppHandle) {
    let shell = app.state::<Shell>();
    let _one = shell.stopping.lock().unwrap();
    shell.quitting.store(true, Ordering::SeqCst);
    send(app, json!({"call": "quit"}));
    let child = shell.child.lock().unwrap().take();
    if let Some(mut child) = child {
        let deadline = Instant::now() + QUIT_WAIT;
        while !matches!(child.try_wait(), Ok(Some(_))) {
            if Instant::now() > deadline {
                let _ = child.kill();
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

/// Say what went wrong, then end (from a thread other than the main one: the
/// dialog blocks until it is closed).
fn fail(app: &AppHandle, message: &str) {
    app.state::<Shell>().quitting.store(true, Ordering::SeqCst);
    app.dialog().message(message).title("Subtle").kind(MessageDialogKind::Error).blocking_show();
    end(app);
}

fn end(app: &AppHandle) {
    let shell = app.state::<Shell>();
    shell.quitting.store(true, Ordering::SeqCst);
    let child = shell.child.lock().unwrap().take();
    if let Some(mut child) = child {
        let _ = child.kill();
    }
    app.exit(1);
}
