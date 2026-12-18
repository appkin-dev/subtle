//! Where Subtle keeps its models, settings and recordings, and moving them there from
//! where an earlier Subtle kept them.

use std::path::{Path, PathBuf};

/// The app's identifier (tauri.conf.json): the data folder is named by it.
pub const APP_ID: &str = "io.github.muspelheim.subtle";

/// Models, settings and saved sessions, in a folder named by the app's identifier
/// (the installer puts the app itself in %LOCALAPPDATA%\Subtle, and its uninstaller
/// offers to delete this one): %LOCALAPPDATA%\<id> on Windows,
/// ~/Library/Application Support/<id> on macOS, $XDG_DATA_HOME/<id> on Linux.
/// `SUBTLE_DATA_DIR` puts it elsewhere (the tests, a portable copy).
pub fn data_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("SUBTLE_DATA_DIR").filter(|d| !d.is_empty()) {
        return PathBuf::from(dir);
    }
    if cfg!(windows) {
        let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(|| home().join("AppData").join("Local"));
        return local.join(APP_ID);
    }
    if cfg!(target_os = "macos") {
        return home().join("Library").join("Application Support").join(APP_ID);
    }
    std::env::var_os("XDG_DATA_HOME")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".local").join("share"))
        .join(APP_ID)
}

pub fn home() -> PathBuf {
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(var).map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."))
}

pub fn sessions_dir() -> PathBuf {
    data_dir().join("sessions")
}

/// What Subtle kept in its first folder (%LOCALAPPDATA%\subtle). Named one by one: that
/// folder is now also where Windows installs the app.
const EARLIER: &[&str] = &[
    "models", "llama.cpp", "sessions", "dictations", "settings.json", "subtle.db", "subtle.db-wal", "subtle.db-shm",
    "subtle.log", "llama-server.log",
];

/// Move an earlier Subtle's data (run.cmd's, Windows only) into data_dir(), once
/// (renames: instant on one disk). Everything goes into a folder next to it, renamed
/// to data_dir() at the end, so data_dir() never holds half of it: if something is in
/// use (that Subtle still runs), what moved goes back, and what could not go back
/// moves on at the next start.
pub fn migrate_data() -> Result<(), String> {
    if !cfg!(windows) || std::env::var_os("SUBTLE_DATA_DIR").is_some() {
        return Ok(());
    }
    let Some(local) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) else { return Ok(()) };
    migrate(&local.join("subtle"), &data_dir())
}

fn migrate(old: &Path, new: &Path) -> Result<(), String> {
    if new.exists() {
        return Ok(());
    }
    let moving = new.with_file_name(format!("{}.moving", new.file_name().unwrap_or_default().to_string_lossy()));
    let found: Vec<PathBuf> =
        if old.is_dir() { EARLIER.iter().map(|n| old.join(n)).filter(|p| p.exists()).collect() } else { Vec::new() };
    if found.is_empty() && !moving.exists() {
        return Ok(());
    }
    let mut moved: Vec<PathBuf> = Vec::new();
    let result = (|| -> std::io::Result<()> {
        std::fs::create_dir_all(&moving)?;
        for entry in &found {
            let to = moving.join(entry.file_name().unwrap_or_default());
            if to.exists() {
                // the earlier Subtle made it again: never overwrite either
                return Err(std::io::Error::other(format!("both {} and {} exist; keep one", entry.display(), to.display())));
            }
            std::fs::rename(entry, &to)?;
            moved.push(entry.clone());
        }
        std::fs::rename(&moving, new)
    })();
    if let Err(e) = result {
        for entry in moved.iter().rev() {
            if std::fs::rename(moving.join(entry.file_name().unwrap_or_default()), entry).is_err() {
                break;
            }
        }
        let _ = std::fs::remove_dir(&moving);
        return Err(format!(
            "Subtle's data could not move from {} to {} ({e}). Quit the Subtle that is running, close what has its \
             files open, and start again",
            old.display(),
            new.display()
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moves_what_an_earlier_subtle_kept() {
        let root = std::env::temp_dir().join(format!("subtle-migrate-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let old = root.join("subtle");
        std::fs::create_dir_all(old.join("models")).unwrap();
        std::fs::write(old.join("settings.json"), "{}").unwrap();
        std::fs::create_dir_all(old.join("venv")).unwrap();
        let new = root.join(APP_ID);
        migrate(&old, &new).unwrap();
        assert!(new.join("models").is_dir() && new.join("settings.json").is_file());
        assert!(old.join("venv").is_dir(), "run.cmd's venv stays");
        migrate(&old, &new).unwrap(); // once only
        let _ = std::fs::remove_dir_all(&root);
    }
}
