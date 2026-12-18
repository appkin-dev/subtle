//! subtle.log in the data folder: errors and crashes, where a window app without a
//! console can say why it stopped. `logln!` writes a line there (or to stderr before
//! the log is open, and in console modes).

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;

static FILE: Mutex<Option<File>> = Mutex::new(None);

pub fn path() -> PathBuf {
    crate::paths::data_dir().join("subtle.log")
}

/// From now on lines go to subtle.log (appended), and so do panics and the speech
/// engine's warnings.
pub fn to_file() {
    let path = path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(file, "\n--- Subtle {} started {}", env!("CARGO_PKG_VERSION"), chrono::Local::now().format("%Y-%m-%d %H:%M:%S"));
        *FILE.lock().unwrap_or_else(|e| e.into_inner()) = Some(file);
    }
}

pub fn line(text: &str) {
    let mut file = FILE.lock().unwrap_or_else(|e| e.into_inner());
    match file.as_mut() {
        Some(file) => {
            let _ = writeln!(file, "{} {text}", chrono::Local::now().format("%H:%M:%S"));
            let _ = file.flush();
        }
        None => eprintln!("{text}"),
    }
}

#[macro_export]
macro_rules! logln {
    ($($arg:tt)*) => { $crate::log::line(&format!($($arg)*)) };
}

/// Panics anywhere (a worker thread too) go to the log with where they happened.
pub fn catch_panics() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current();
        let name = thread.name().unwrap_or("unnamed");
        let trace = std::backtrace::Backtrace::force_capture();
        line(&format!("panic in thread {name}: {info}\n{trace}"));
        previous(info);
    }));
}

/// transcribe.cpp's and ggml's own messages, from warnings up.
struct Native;

impl ::log::Log for Native {
    fn enabled(&self, metadata: &::log::Metadata) -> bool {
        metadata.level() <= ::log::Level::Warn
    }

    fn log(&self, record: &::log::Record) {
        if self.enabled(record.metadata()) {
            line(&format!("[{}] {}: {}", record.level(), record.target(), record.args()));
        }
    }

    fn flush(&self) {}
}

static NATIVE: Native = Native;

pub fn route_native() {
    if ::log::set_logger(&NATIVE).is_ok() {
        ::log::set_max_level(::log::LevelFilter::Warn);
    }
    transcribe_cpp::init_logging();
}
