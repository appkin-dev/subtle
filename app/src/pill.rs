//! The dictation indicator on the Mac and under X11: a small pill at the bottom of the
//! screen, above every window, while Subtle listens and works. The core says what it shows
//! (overlay.rs; on Windows it draws the pill itself, pill_windows.rs). It must never take focus or a
//! click: the text has to land where the user is typing. It is also kept out of screen
//! captures where the system can (the Mac), so a shared screen in a call does not show it.

use serde_json::Value;
use tauri::{AppHandle, LogicalPosition, LogicalSize, Manager, WebviewUrl, WebviewWindowBuilder};

const WIDTH: f64 = 900.0; // the pill is as wide as its text, in the middle of this
const HEIGHT: f64 = 56.0;
const ABOVE: f64 = 48.0; // from the bottom of the screen's work area

/// Show what the core says, or nothing (`kind` null).
pub fn show(app: &AppHandle, message: Value) {
    let app = app.clone();
    let _ = app.clone().run_on_main_thread(move || {
        if let Err(e) = draw(&app, &message) {
            eprintln!("pill: {e}");
        }
    });
}

fn draw(app: &AppHandle, message: &Value) -> tauri::Result<()> {
    let found = app.get_webview_window("pill");
    if message["kind"].is_null() {
        return found.map_or(Ok(()), |window| window.hide());
    }
    let window = match found {
        Some(window) => window,
        None => {
            WebviewWindowBuilder::new(app, "pill", WebviewUrl::App("pill.html".into()))
                .title("Subtle")
                .inner_size(WIDTH, HEIGHT)
                .decorations(false)
                .transparent(true)
                .shadow(false)
                .focused(false)
                .focusable(false)
                .skip_taskbar(true)
                .always_on_top(true)
                .visible_on_all_workspaces(true)
                .content_protected(true)
                .visible(false)
                .build()?
        }
    };
    // Until its page has loaded there is no `pill` yet; the next message, 80 ms later, draws it.
    window.eval(format!("window.pill && pill({message})"))?;
    if !window.is_visible()? {
        place(app, &window)?;
        window.show()?;
        window.set_ignore_cursor_events(true)?; // once shown: GTK has no window to say it of before
    }
    Ok(())
}

/// Bottom centre of the screen the mouse is on.
fn place(app: &AppHandle, window: &tauri::WebviewWindow) -> tauri::Result<()> {
    let cursor = app.cursor_position()?;
    // On a Mac it is in the main screen's pixels, and screens are looked up by points.
    #[cfg(target_os = "macos")]
    let cursor = cursor.to_logical::<f64>(app.primary_monitor()?.map_or(1.0, |main| main.scale_factor()));
    let monitor = match app.monitor_from_point(cursor.x, cursor.y)? {
        Some(monitor) => Some(monitor),
        None => app.primary_monitor()?,
    };
    if let Some(monitor) = monitor {
        let scale = monitor.scale_factor();
        let (at, size) = (monitor.work_area().position.to_logical::<f64>(scale), monitor.work_area().size.to_logical::<f64>(scale));
        window.set_size(LogicalSize::new(WIDTH, HEIGHT))?;
        window.set_position(LogicalPosition::new(at.x + (size.width - WIDTH) / 2.0, at.y + size.height - HEIGHT - ABOVE))?;
    }
    Ok(())
}
