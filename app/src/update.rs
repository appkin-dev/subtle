//! Updates (docs/development.md, "Updates and releases"): 20 s after the start, then every hour and on
//! "Check now", the updater plugin reads the manifest, and takes a newer version
//! only with a signature by `updater.pub`'s key that names that version
//! (`requireSignedVersion`). It downloads at once and installs once the core says
//! nothing runs (no meeting, dictation, file or notes): the core saves and stops first,
//! then Windows runs the setup passively and it restarts the app; macOS and Linux swap
//! the app and it restarts here. Each step goes to the core, which shows it in
//! Settings. A version that could not be installed is not tried again by itself
//! ("Check now" does), and when the core does not start the shell offers a newer
//! version, which may mend it (`newer`, `install_now`). Development builds (debug)
//! never update themselves, nor does Linux's .deb: its files are the system's, and it
//! would take root. Nor does Windows' program alone (Subtle-x64.exe): the setup an
//! update runs would install a second Subtle, in %LOCALAPPDATA%\Subtle, and start that.

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::Duration;

use serde_json::{json, Value};
use tauri::{AppHandle, Manager};
use tauri_plugin_updater::{Update, UpdaterExt};

use crate::shell::{stop_core, Shell};

/// The updater's public key: one line, or the placeholder that turns updates off.
pub const PUBKEY: &str = include_str!("../updater.pub");
const FIRST_CHECK: Duration = Duration::from_secs(20);
const EVERY: Duration = Duration::from_secs(60 * 60);
const IDLE_POLL: Duration = Duration::from_secs(30);

/// Why this build does not update itself, if it does not.
fn off() -> Option<&'static str> {
    if PUBKEY.starts_with("PLACEHOLDER") {
        Some("this build has no update key")
    } else if cfg!(debug_assertions) {
        Some("a development build does not update itself")
    } else if cfg!(windows) && !installed() {
        Some("only the installed Subtle updates itself: download newer versions from https://github.com/appkin-dev/subtle/releases")
    } else if cfg!(target_os = "linux") && std::env::var_os("APPIMAGE").is_none() {
        Some("only the AppImage updates itself: install newer packages from https://github.com/appkin-dev/subtle/releases")
    } else {
        None
    }
}

/// Whether the setup installed this program. The program alone runs without one,
/// wherever it is.
fn installed() -> bool {
    std::env::current_exe().is_ok_and(|exe| has_uninstaller(&exe))
}

/// The setup leaves its uninstaller beside the program it installs.
fn has_uninstaller(exe: &Path) -> bool {
    exe.parent().is_some_and(|dir| dir.join("uninstall.exe").is_file())
}

pub fn start(app: &AppHandle) {
    let current = app.package_info().version.to_string();
    if let Some(why) = off() {
        return report(app, json!({"state": "off", "current": current, "message": why}));
    }
    report(app, json!({"state": "current", "current": current}));
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let mut asked = wait(&app, FIRST_CHECK).await;
        loop {
            once(&app, asked).await;
            asked = wait(&app, EVERY).await;
        }
    });
}

/// This long, or until "Check now" (then true).
async fn wait(app: &AppHandle, how_long: Duration) -> bool {
    let shell = app.state::<Shell>();
    tokio::select! {
        _ = tokio::time::sleep(how_long) => false,
        _ = shell.check_now.notified() => true,
    }
}

async fn once(app: &AppHandle, asked: bool) {
    let current = app.package_info().version.to_string();
    report(app, json!({"state": "checking", "current": current}));
    let found = match app.updater() {
        Ok(updater) => updater.check().await,
        Err(e) => Err(e),
    };
    let update = match found {
        Ok(Some(update)) => update,
        Ok(None) => {
            forget_failure(app);
            return report(app, json!({"state": "current", "current": current}));
        }
        Err(e) => return report(app, json!({"state": "error", "current": current, "message": e.to_string()})),
    };
    let version = update.version.clone();
    if let Some(why) = failure(app, &version).filter(|_| !asked) {
        let message = format!("Version {version} could not be installed ({why}). Check now tries again{}.", MANUALLY);
        return report(app, json!({"state": "error", "current": current, "message": message}));
    }
    let (mut got, mut shown) = (0u64, 0u64);
    let downloaded = update
        .download(
            |chunk, total| {
                got += chunk as u64;
                let percent = total.map_or(0, |t| got * 100 / t.max(1));
                if percent >= shown + 5 {
                    shown = percent;
                    report(app, json!({"state": "downloading", "current": current, "version": version, "progress": percent}));
                }
            },
            || {},
        )
        .await;
    let bytes = match downloaded {
        Ok(bytes) => bytes,
        Err(e) => return report(app, json!({"state": "error", "current": current, "message": e.to_string()})),
    };
    report(app, json!({"state": "ready", "current": current, "version": version}));
    while !idle(app).await {
        tokio::time::sleep(IDLE_POLL).await;
    }
    report(app, json!({"state": "installing", "current": current, "version": version}));
    let handle = app.clone();
    let _ = tauri::async_runtime::spawn_blocking(move || stop_core(&handle)).await;
    if app.state::<Shell>().quit_asked.load(Ordering::SeqCst) {
        return; // Quit meanwhile: it ends the app, which installs at the next start
    }
    if let Err(e) = update.install(&bytes) {
        // Nothing changed: start again in this version, which leaves that one alone.
        remember_failure(app, &version, &e.to_string());
    }
    app.restart(); // Windows does not get here: the setup has taken over
}

/// A version newer than this one, if the update server has it. A short check:
/// nothing shows while it runs.
pub async fn newer(app: &AppHandle) -> Option<Update> {
    if off().is_some() {
        return None;
    }
    let updater = app.updater_builder().timeout(Duration::from_secs(15)).build().ok()?;
    updater.check().await.ok().flatten()
}

/// Download and install `update`, which the user asked for (Windows: the setup
/// takes over, other systems restart here). Returns only why it could not.
pub async fn install_now(app: &AppHandle, mut update: Update) -> String {
    update.timeout = Some(Duration::from_secs(15 * 60)); // a dead connection, not a slow one
    let installed = match update.download(|_, _| {}, || {}).await {
        Ok(bytes) => update.install(&bytes),
        Err(e) => Err(e),
    };
    match installed {
        Ok(()) => app.restart(),
        Err(e) => e.to_string(),
    }
}

/// Where to get the installer by hand.
const MANUALLY: &str = if cfg!(windows) {
    ", or install it from https://github.com/appkin-dev/subtle/releases/latest/download/Subtle-x64-setup.exe"
} else if cfg!(target_os = "linux") {
    ", or download it from https://github.com/appkin-dev/subtle/releases/latest/download/Subtle-amd64.AppImage"
} else if cfg!(target_arch = "aarch64") {
    ", or install it from https://github.com/appkin-dev/subtle/releases/latest/download/Subtle-arm64.dmg"
} else {
    ", or install it from https://github.com/appkin-dev/subtle/releases/latest/download/Subtle-x64.dmg"
};

/// A version whose install failed, and why ({"version", "message"}): the restart
/// after it must not try it again by itself.
fn failure_file(app: &AppHandle) -> Option<PathBuf> {
    app.path().app_local_data_dir().ok().map(|dir| dir.join("update-failed.json"))
}

fn failure(app: &AppHandle, version: &str) -> Option<String> {
    let text = std::fs::read_to_string(failure_file(app)?).ok()?;
    let failed: Value = serde_json::from_str(&text).ok()?;
    (failed["version"] == version).then(|| failed["message"].as_str().unwrap_or("").to_string())
}

fn remember_failure(app: &AppHandle, version: &str, message: &str) {
    if let Some(path) = failure_file(app) {
        let _ = std::fs::write(path, json!({"version": version, "message": message}).to_string());
    }
}

fn forget_failure(app: &AppHandle) {
    if let Some(path) = failure_file(app) {
        let _ = std::fs::remove_file(path);
    }
}

/// Whether nothing runs in the core now.
async fn idle(app: &AppHandle) -> bool {
    match app.state::<Shell>().controller() {
        Some(controller) => tauri::async_runtime::spawn_blocking(move || !controller.busy()).await.unwrap_or(false),
        None => true,
    }
}

/// Settings › Updates shows it.
fn report(app: &AppHandle, state: Value) {
    if let Some(controller) = app.state::<Shell>().controller() {
        controller.set_update(state);
    }
}

#[cfg(test)]
mod tests {
    use super::has_uninstaller;

    #[test]
    fn only_the_installed_program_updates() {
        let dir = std::env::temp_dir().join(format!("subtle-update-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("Subtle.exe");
        assert!(!has_uninstaller(&exe), "the program alone");
        std::fs::write(dir.join("uninstall.exe"), b"").unwrap();
        assert!(has_uninstaller(&exe), "installed by the setup");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
