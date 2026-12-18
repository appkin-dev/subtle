//! Subtle's window, tray, one running copy, start with the computer, and updates
//! (update.rs), around the core in this same process: the controller, the page's server
//! on 127.0.0.1, the hotkeys and the dictation pill. The window shows the page the
//! server serves.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::webview::Color;
use tauri::{AppHandle, Manager, RunEvent, WebviewUrl, WebviewWindowBuilder, WindowEvent, Wry};
use tauri_plugin_autostart::ManagerExt;
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};

use crate::controller::Controller;
use crate::hotkeys::Hotkeys;
use crate::overlay::{Look, Overlay, Painter};
use crate::server::Server;
use crate::update;

/// The audio and video files the file picker offers.
const FILE_TYPES: &[&str] = &["mp4", "m4a", "mp3", "wav", "webm", "mkv", "mov", "ogg", "opus", "flac", "aac"];

struct Core {
    controller: Arc<Controller>,
    hotkeys: Arc<Hotkeys>,
    overlay: Arc<Overlay>,
}

#[derive(Default)]
pub struct Shell {
    core: Mutex<Option<Core>>,
    settings: Mutex<Value>,
    recording: AtomicBool,
    meeting: Mutex<Option<MenuItem<Wry>>>,
    /// One stop at a time: Quit and the updater may both stop the core.
    stopping: Mutex<()>,
    /// The user asked to quit: an update must not start the app again.
    pub quit_asked: AtomicBool,
    /// Check for an update now, not at the next hour (Settings, "Check now").
    pub check_now: tokio::sync::Notify,
}

impl Shell {
    pub fn controller(&self) -> Option<Arc<Controller>> {
        self.core.lock().unwrap().as_ref().map(|c| c.controller.clone())
    }
}

/// The app; `quit`: tell the Subtle that runs to quit (none runs: nothing to do).
pub fn run(hidden: bool, quit_running: bool) -> i32 {
    let context = tauri::generate_context!();
    // "Subtle", the name run.cmd's Run entry had: enabling replaces that one.
    let autostart = tauri_plugin_autostart::Builder::new().app_name("Subtle").args(["--hidden"]);
    #[cfg(target_os = "macos")]
    let autostart = autostart.macos_launcher(tauri_plugin_autostart::MacosLauncher::LaunchAgent);
    let builder = tauri::Builder::default()
        // First: a second launch only shows this one's window, or is a shortcut of the
        // user's desktop (Wayland, where Subtle cannot have hotkeys of its own).
        .plugin(tauri_plugin_single_instance::init(|app, args, _cwd| match args.get(1).map(String::as_str) {
            Some("--dictate") => {
                if let Some(core) = app.state::<Shell>().core.lock().unwrap().as_ref() {
                    core.hotkeys.toggle_dictation();
                }
            }
            Some("--meeting") => {
                if let Some(controller) = app.state::<Shell>().controller() {
                    std::thread::spawn(move || controller.toggle_meeting());
                }
            }
            Some("--quit") => quit(app),
            _ => show(app),
        }))
        .plugin(tauri_plugin_dialog::init())
        .plugin(autostart.build())
        .plugin(tauri_plugin_updater::Builder::new().pubkey(update::PUBKEY.trim()).build());
    #[cfg(not(windows))]
    let builder = builder.plugin(tauri_plugin_global_shortcut::Builder::new().build());
    let app = builder
        .manage(Shell::default())
        .setup(move |app| {
            if quit_running {
                // no other Subtle ran (one that did has got the --quit and this one ended)
                std::process::exit(0);
            }
            let handle = app.handle().clone();
            #[cfg(not(windows))]
            let _ = crate::keys_other::APP.set(handle.clone());
            std::thread::spawn(move || {
                if let Err(e) = start_core(&handle, hidden) {
                    crate::logln!("Subtle could not start: {e}");
                    did_not_start(&handle, &format!("Subtle could not start: {e}"));
                }
            });
            Ok(())
        })
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                if window.label() != "main" {
                    return;
                }
                api.prevent_close();
                let app = window.app_handle();
                if app.tray_by_id("subtle").is_some() {
                    let _ = window.hide(); // it keeps running in the tray
                } else {
                    quit(app);
                }
            }
        })
        .build(context);
    let app = match app {
        Ok(app) => app,
        Err(e) => {
            crate::system::alert(&format!("Subtle could not start: {e}"));
            return 1;
        }
    };
    app.run(|_app, event| {
        #[cfg(target_os = "macos")]
        if let RunEvent::Reopen { .. } = event {
            return show(_app); // a click on its icon in the Dock
        }
        // The window is hidden, never closed, so this is a quit the shell did not ask for
        // (the OS signing out): only `app.exit` ends the shell.
        if let RunEvent::ExitRequested { code: None, api, .. } = event {
            api.prevent_exit();
        }
    });
    0
}

/// The core: settings, models, the page's server, hotkeys, the pill. Then the window.
fn start_core(app: &AppHandle, hidden: bool) -> Result<(), String> {
    let controller = Controller::new("auto");
    {
        let mut hooks = controller.hooks.write().unwrap();
        let handle = app.clone();
        hooks.show_window = Some(Box::new(move || show(&handle)));
        let handle = app.clone();
        hooks.check_updates = Some(Box::new(move || handle.state::<Shell>().check_now.notify_one())); // the shell updates the app
        let handle = app.clone();
        hooks.pick_file = Some(Box::new(move || {
            handle.dialog().file().add_filter("Audio and video", FILE_TYPES).blocking_pick_file().map(|p| p.to_string())
        }));
    }
    let server = Server::start(controller.clone(), 0)?;
    let hotkeys = Hotkeys::new(&controller);
    hotkeys.start();
    let overlay = Overlay::new(painter(app)); // dictation happens in other apps: the pill shows there
    {
        let overlay = overlay.clone();
        *hotkeys.dictation.on_level.lock().unwrap() = Some(Box::new(move |rms| overlay.level(rms)));
    }
    {
        let (weak_overlay, weak_controller) = (Arc::downgrade(&overlay), Arc::downgrade(&controller));
        controller.listen(Box::new(move |event| {
            if let (Some(overlay), Some(controller)) = (weak_overlay.upgrade(), weak_controller.upgrade()) {
                overlay.on_event(event, controller.settings.bool("dictation_overlay"));
            }
        }));
        let handle = app.clone();
        controller.listen(Box::new(move |event| match event["type"].as_str() {
            Some("status") => on_status(&handle, event),
            Some("settings") => on_settings(&handle, event),
            _ => {}
        }));
    }
    let shell = app.state::<Shell>();
    *shell.settings.lock().unwrap() = controller.public_settings();
    shell.recording.store(controller.status()["recording"].as_bool().unwrap_or(false), Ordering::SeqCst);
    *shell.core.lock().unwrap() = Some(Core { controller: controller.clone(), hotkeys, overlay });
    controller.boot();
    on_ready(app, &server.url, hidden)
}

fn painter(app: &AppHandle) -> Box<dyn Painter> {
    struct Nothing;
    impl Painter for Nothing {
        fn paint(&self, _: Option<Look>) {}
    }
    #[cfg(windows)]
    {
        let _ = app;
        match crate::pill_windows::WindowsPill::start() {
            Some(pill) => Box::new(pill),
            None => Box::new(Nothing),
        }
    }
    #[cfg(not(windows))]
    {
        #[cfg(target_os = "linux")]
        if crate::system::wayland() {
            return Box::new(crate::overlay::Notification::new());
        }
        struct ShellPill(AppHandle);
        impl Painter for ShellPill {
            fn paint(&self, look: Option<Look>) {
                crate::pill::show(&self.0, look.map_or(json!({"kind": null}), |l| l.to_json()));
            }
        }
        let _ = Nothing;
        Box::new(ShellPill(app.clone()))
    }
}

/// The core did not start: say why, and when there is a newer version (this one may be
/// broken, that one may mend it), offer to install it. Then end.
fn did_not_start(app: &AppHandle, why: &str) {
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
        return app.exit(1);
    }
    let error = tauri::async_runtime::block_on(update::install_now(app, update));
    fail(app, &format!("{why}\n\nThe update could not be installed: {error}"));
}

fn on_ready(app: &AppHandle, url: &str, hidden: bool) -> Result<(), String> {
    let url = url.parse().map_err(|e| format!("the window's address: {e}"))?;
    // Never hidden without a tray: there would be no way back to it.
    let visible = !(setting(app, "tray", true) && (hidden || setting(app, "start_hidden", false)));
    WebviewWindowBuilder::new(app, "main", WebviewUrl::External(url))
        .title("Subtle")
        .inner_size(1200.0, 780.0)
        .min_inner_size(720.0, 480.0)
        .background_color(Color(0x18, 0x1a, 0x1e, 0xff)) // --bg
        .always_on_top(setting(app, "on_top", false))
        .visible(visible)
        .build()
        .map_err(|e| format!("Subtle's window could not open: {e}"))?;
    sync_tray(app);
    sync_autostart(app);
    update::start(app);
    Ok(())
}

/// The tray icon as the settings say: built, or removed, when they change.
fn sync_tray(app: &AppHandle) {
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        let wanted = setting(&handle, "tray", true);
        let there = handle.tray_by_id("subtle").is_some();
        if wanted && !there {
            if let Err(e) = build_tray(&handle) {
                crate::logln!("tray: {e}");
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
            "meeting" => {
                if let Some(controller) = app.state::<Shell>().controller() {
                    std::thread::spawn(move || controller.toggle_meeting());
                }
            }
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
    // Not under the lock: set_text waits for the main thread, which may be waiting for this lock (sync_tray).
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

/// Start with the computer as the settings say. Enabling always writes the entry: on
/// Windows `is_enabled` only sees that one named "Subtle" exists, and run.cmd's (the
/// app before the installer) has that name.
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
        crate::logln!("autostart: {e}");
    }
}

fn setting(app: &AppHandle, key: &str, default: bool) -> bool {
    app.state::<Shell>().settings.lock().unwrap()[key].as_bool().unwrap_or(default)
}

pub fn show(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}

/// Quit: the core saves a running meeting first, then the shell ends.
fn quit(app: &AppHandle) {
    if app.state::<Shell>().quit_asked.swap(true, Ordering::SeqCst) {
        return;
    }
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.hide(); // saving the meeting can take seconds: no frozen window meanwhile
    }
    let app = app.clone();
    std::thread::spawn(move || {
        stop_core(&app);
        app.exit(0);
    });
}

/// Stop the core and wait until it has (blocking): it saves a running meeting first.
pub fn stop_core(app: &AppHandle) {
    let shell = app.state::<Shell>();
    let _one = shell.stopping.lock().unwrap();
    let core = shell.core.lock().unwrap().take();
    if let Some(core) = core {
        core.overlay.stop();
        core.hotkeys.stop();
        core.controller.shutdown();
    }
}

/// Say what went wrong, then end (from a thread other than the main one: the dialog
/// blocks until it is closed).
fn fail(app: &AppHandle, message: &str) {
    app.dialog().message(message).title("Subtle").kind(MessageDialogKind::Error).blocking_show();
    stop_core(app);
    app.exit(1);
}

#[allow(dead_code)]
fn unused() -> Value {
    json!(null)
}
