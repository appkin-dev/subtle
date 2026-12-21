//! The dictation indicator: a small pill at the bottom of the screen you are typing on,
//! above every window, while Subtle listens and works.
//!
//! On Windows Subtle draws it itself (pill_windows.rs): a layered tool window that never
//! takes the focus or a click, kept out of screen captures. Elsewhere the shell shows it
//! (pill.rs); under Wayland, where an app cannot put a window in place, a notification.

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::dictation::seconds;

pub const BARS: usize = 5;
/// animation step while listening or working
const FRAME: Duration = Duration::from_millis(80);

/// What the pill shows now: kind (listening, working, done, error), text, detail (dimmer:
/// times, steps), the mic's levels, the step of the working dots.
#[derive(Debug, Clone, PartialEq)]
pub struct Look {
    pub kind: String,
    pub text: String,
    pub detail: String,
    pub levels: Vec<f32>,
    pub phase: u64,
}

impl Look {
    #[cfg_attr(windows, allow(dead_code))]
    pub fn to_json(&self) -> Value {
        json!({"kind": self.kind, "text": self.text, "detail": self.detail, "levels": self.levels, "phase": self.phase})
    }
}

/// Draws the pill: `paint(None)` takes it down.
pub trait Painter: Send + Sync {
    fn paint(&self, look: Option<Look>);
    fn stop(&self) {}
}

#[derive(Default)]
struct State {
    kind: Option<String>,
    text: String,
    detail: String,
    until: Option<Instant>,
    /// when listening, or the work after it, began
    since: Option<Instant>,
    levels: VecDeque<f32>,
    phase: u64,
    shown: bool,
    stopped: bool,
}

impl State {
    /// When the pill has to be drawn again without anybody asking, `frame` being the time
    /// of its next animation step. None: not until something changes.
    fn next(&self, frame: Instant) -> Option<Instant> {
        let frame = matches!(self.kind.as_deref(), Some("listening" | "working")).then_some(frame);
        [frame, self.until].into_iter().flatten().min()
    }
}

/// The state, and the word that it changed (for the tick thread, which sleeps meanwhile).
type Shared = Arc<(Mutex<State>, Condvar)>;

/// `show(kind, text)` puts the pill up (or changes it), `level(rms)` feeds the listening
/// bars, `hide()` takes it down; `hide_after` hides it later. While listening or working,
/// the pill counts the seconds: how long the user has spoken, then how long they waited.
pub struct Overlay {
    shared: Shared,
    /// what was looked at last is painted last
    painting: Mutex<()>,
    painter: Box<dyn Painter>,
}

fn short(message: &str) -> String {
    let first = message.split(". ").next().unwrap_or("").trim();
    if first.chars().count() <= 70 {
        first.to_string()
    } else {
        first.chars().take(69).collect::<String>() + "…"
    }
}

impl Overlay {
    pub fn new(painter: Box<dyn Painter>) -> Arc<Overlay> {
        let shared = Shared::default();
        let overlay = Arc::new(Overlay { shared: shared.clone(), painting: Mutex::new(()), painter });
        let weak = Arc::downgrade(&overlay);
        std::thread::Builder::new().name("overlay-tick".into()).spawn(move || run(&shared, &weak)).expect("overlay thread");
        overlay
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.shared.0.lock().unwrap()
    }

    pub fn show(&self, kind: &str, text: &str, hide_after: Option<f64>, detail: &str) {
        {
            let mut s = self.state();
            if kind == "listening" && s.kind.as_deref() != Some("listening") {
                s.levels.clear();
            }
            if s.kind.as_deref() != Some(kind) && (kind == "listening" || kind == "working") {
                s.since = Some(Instant::now());
            }
            s.kind = Some(kind.to_string());
            s.text = text.to_string();
            s.detail = detail.to_string();
            s.until = hide_after.map(|h| Instant::now() + Duration::from_secs_f64(h));
        }
        self.shared.1.notify_all();
        self.draw();
    }

    pub fn level(&self, rms: f32) {
        let mut s = self.state();
        if s.levels.len() == BARS {
            s.levels.pop_front();
        }
        s.levels.push_back((rms / 0.08).sqrt().min(1.0)); // speech sits around 0.02-0.1 RMS
    }

    pub fn hide(&self) {
        {
            let mut s = self.state();
            s.kind = None;
            s.until = None;
        }
        self.draw();
    }

    pub fn stop(&self) {
        self.end();
        let _one = self.painting.lock().unwrap();
        self.painter.paint(None);
        self.painter.stop();
    }

    /// The tick thread ends, and nothing is painted any more.
    fn end(&self) {
        {
            let mut s = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
            s.stopped = true;
            s.kind = None;
            s.shown = false;
        }
        self.shared.1.notify_all();
    }

    fn look(&self) -> Option<Look> {
        let s = self.state();
        let kind = s.kind.clone().filter(|_| !s.stopped)?;
        // a passing message counts nothing
        let counting = (kind == "listening" || kind == "working") && s.until.is_none();
        let detail = if counting {
            format!("{:.1} s", s.since.map_or(0.0, |t| t.elapsed().as_secs_f64()))
        } else {
            s.detail.clone()
        };
        Some(Look { kind, text: s.text.clone(), detail, levels: s.levels.iter().copied().collect(), phase: s.phase / 4 })
    }

    fn draw(&self) {
        let _one = self.painting.lock().unwrap();
        let look = self.look();
        let shown = std::mem::replace(&mut self.state().shown, look.is_some());
        if look.is_some() || shown {
            self.painter.paint(look);
        }
    }

    /// Follow the app's dictation events, and say when a call looks over.
    pub fn on_event(&self, event: &Value, enabled: bool) {
        let kind = self.state().kind.clone();
        let busy = matches!(kind.as_deref(), Some("listening" | "working"));
        if event["type"] == "call_over" && !busy {
            if event["stopped"].as_bool().unwrap_or(false) {
                return self.show("done", "Recording stopped: the call is over", Some(8.0), "");
            }
            return self.show("error", "Is the call over? Recording stops soon", Some(12.0), "to keep it, open Subtle");
        }
        if event["type"] != "dictation" {
            return;
        }
        if !enabled {
            return self.hide();
        }
        let text = |key: &str| event[key].as_str().filter(|s| !s.is_empty()).map(str::to_string);
        match event["state"].as_str() {
            Some("listening") => self.show("listening", "Listening", None, ""),
            Some("working") => {
                if text("error").is_none() {
                    // a recovered step ("Not polished: ...") is not the end
                    self.show("working", &text("step").unwrap_or_else(|| "Transcribing".into()), None, "");
                }
            }
            _ => {
                if let Some(wait) = text("wait") {
                    // not started: what it waits for (the speech model, downloading)
                    self.show("working", &short(&wait), Some(3.0), "");
                } else if let Some(error) = text("error") {
                    self.show("error", &short(&error), Some(4.0), "");
                } else if event["result"]["copied"].as_bool() == Some(true) {
                    let key = if cfg!(target_os = "macos") { "Cmd" } else { "Ctrl" };
                    self.show("done", &format!("Copied: paste it with {key}+V"), Some(5.0), "");
                } else if event["result"].is_object() {
                    let total = event["result"]["timings"]["total"].as_f64().unwrap_or(0.0);
                    let summary = event["result"]["summary"].as_str().unwrap_or("");
                    self.show("done", &format!("Pasted in {}", seconds(total)), Some(3.0), summary);
                } else if let Some(note) = text("note") {
                    self.show("done", &note, Some(1.5), "");
                } else {
                    self.hide();
                }
            }
        }
    }
}

impl Drop for Overlay {
    fn drop(&mut self) {
        self.end(); // its thread waits for a word
    }
}

/// The tick thread: animate while listening or working, hide a passing message when it is
/// due, and sleep the rest of the time (most of the day).
fn run(shared: &Shared, overlay: &Weak<Overlay>) {
    let (state, changed) = &**shared;
    let mut frame = Instant::now();
    loop {
        {
            let mut s = state.lock().unwrap();
            loop {
                if s.stopped {
                    return;
                }
                let now = Instant::now();
                match s.next(frame) {
                    Some(at) if at <= now => break,
                    Some(at) => s = changed.wait_timeout(s, at - now).unwrap().0,
                    None => {
                        s = changed.wait(s).unwrap();
                        frame = Instant::now() + FRAME; // what woke it has been drawn
                    }
                }
            }
            if s.until.is_some_and(|until| Instant::now() >= until) {
                s.kind = None;
                s.until = None;
            }
            s.phase += 1;
        }
        frame = Instant::now() + FRAME;
        let Some(overlay) = overlay.upgrade() else { return };
        overlay.draw();
    }
}

/// The pill as a desktop notification, changed in place (gdbus comes with every GTK desktop).
#[cfg(target_os = "linux")]
pub struct Notification {
    state: Mutex<(u32, Option<(String, String)>)>,
}

#[cfg(target_os = "linux")]
impl Notification {
    pub fn new() -> Notification {
        Notification { state: Mutex::new((0, None)) }
    }

    fn call(method: &str, args: &[&str]) -> String {
        let mut command = std::process::Command::new("gdbus");
        command.args(["call", "--session", "--dest", "org.freedesktop.Notifications", "--object-path", "/org/freedesktop/Notifications", "--method"]);
        command.arg(format!("org.freedesktop.Notifications.{method}")).arg("--").args(args);
        command.output().map(|o| String::from_utf8_lossy(&o.stdout).to_string()).unwrap_or_default()
    }
}

#[cfg(target_os = "linux")]
impl Painter for Notification {
    fn paint(&self, look: Option<Look>) {
        let mut state = self.state.lock().unwrap();
        let said = look.as_ref().map(|l| (l.kind.clone(), l.text.clone()));
        if said == state.1 {
            return; // no need to count the seconds there
        }
        state.1 = said;
        let Some(look) = look else {
            Self::call("CloseNotification", &[&state.0.to_string()]);
            return;
        };
        let body = if look.kind == "done" || look.kind == "error" { look.detail.clone() } else { String::new() };
        let id = state.0.to_string();
        let answer = Self::call("Notify", &["Subtle", &id, "", &look.text, &body, "[]", "{'transient': <true>}", "5000"]);
        if let Some(n) = regex::Regex::new(r"uint32 (\d+)").ok().and_then(|r| r.captures(&answer).and_then(|c| c[1].parse().ok())) {
            state.0 = n;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Seen(Arc<Mutex<Vec<Option<Look>>>>);

    impl Painter for Seen {
        fn paint(&self, look: Option<Look>) {
            self.0.lock().unwrap().push(look);
        }
    }

    #[test]
    fn dictation_events_become_the_pill() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let overlay = Overlay::new(Box::new(Seen(seen.clone())));
        overlay.on_event(&json!({"type": "dictation", "state": "listening"}), true);
        assert_eq!(seen.lock().unwrap().last().unwrap().as_ref().unwrap().text, "Listening");
        overlay.on_event(&json!({"type": "dictation", "state": "ready", "result": {"copied": false, "timings": {"total": 0.456}, "summary": "recognize 0.03 s"}}), true);
        let last = seen.lock().unwrap().last().cloned().unwrap().unwrap();
        assert_eq!((last.kind.as_str(), last.text.as_str(), last.detail.as_str()), ("done", "Pasted in 0.46 s", "recognize 0.03 s"));
        overlay.on_event(&json!({"type": "dictation", "state": "ready", "error": "Not typed: the model is down. Try later"}), true);
        assert_eq!(seen.lock().unwrap().last().unwrap().as_ref().unwrap().text, "Not typed: the model is down");
        overlay.on_event(&json!({"type": "dictation", "state": "listening"}), false);
        assert_eq!(*seen.lock().unwrap().last().unwrap(), None);
        overlay.stop();
    }

    #[test]
    fn it_ticks_only_while_something_moves() {
        let now = Instant::now();
        let frame = now + FRAME;
        let state = |kind: Option<&str>, until| State { kind: kind.map(str::to_string), until, ..Default::default() };
        assert_eq!(state(None, None).next(frame), None);
        assert_eq!(state(Some("listening"), None).next(frame), Some(frame));
        let until = now + Duration::from_secs(3);
        assert_eq!(state(Some("done"), Some(until)).next(frame), Some(until), "one wait, no frames");
        assert_eq!(state(Some("working"), Some(until)).next(frame), Some(frame));
        assert_eq!(state(Some("working"), Some(now)).next(frame), Some(now));
    }

    #[test]
    fn it_moves_passes_and_ends() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let overlay = Overlay::new(Box::new(Seen(seen.clone())));
        let count = || seen.lock().unwrap().len();
        std::thread::sleep(3 * FRAME);
        assert_eq!(count(), 0, "no pill: nothing to draw");
        overlay.show("listening", "Listening", None, "");
        let until = Instant::now() + Duration::from_secs(5);
        while count() < 4 && Instant::now() < until {
            std::thread::sleep(FRAME / 4);
        }
        assert!(count() >= 4, "the bars and the seconds move");
        overlay.show("done", "Pasted", Some(0.2), "");
        while seen.lock().unwrap().last() != Some(&None) && Instant::now() < until {
            std::thread::sleep(FRAME / 4);
        }
        assert_eq!(seen.lock().unwrap().last(), Some(&None), "a passing message goes by itself");

        // the thread neither keeps the overlay nor outlives it
        let shared = Arc::downgrade(&overlay.shared);
        drop(overlay);
        while shared.strong_count() > 0 && Instant::now() < until {
            std::thread::sleep(FRAME / 4);
        }
        assert_eq!(shared.strong_count(), 0);
    }
}
