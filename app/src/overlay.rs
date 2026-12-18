//! The dictation indicator: a small pill at the bottom of the screen you are typing on,
//! above every window, while Subtle listens and works.
//!
//! On Windows Subtle draws it itself (pill_windows.rs): a layered tool window that never
//! takes the focus or a click, kept out of screen captures. Elsewhere the shell shows it
//! (pill.rs); under Wayland, where an app cannot put a window in place, a notification.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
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

/// `show(kind, text)` puts the pill up (or changes it), `level(rms)` feeds the listening
/// bars, `hide()` takes it down; `hide_after` hides it later. While listening or working,
/// the pill counts the seconds: how long the user has spoken, then how long they waited.
pub struct Overlay {
    state: Mutex<State>,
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
        let overlay = Arc::new(Overlay { state: Mutex::default(), painting: Mutex::new(()), painter });
        let weak = Arc::downgrade(&overlay);
        std::thread::Builder::new()
            .name("overlay-tick".into())
            .spawn(move || loop {
                std::thread::sleep(FRAME);
                let Some(overlay) = weak.upgrade() else { return };
                if !overlay.tick() {
                    return;
                }
            })
            .expect("overlay thread");
        overlay
    }

    /// Animate while listening or working; hide when a final message is due. False once stopped.
    fn tick(&self) -> bool {
        let redraw = {
            let mut s = self.state.lock().unwrap();
            if s.stopped {
                return false;
            }
            let due = s.until.is_some_and(|u| Instant::now() >= u);
            if due {
                s.kind = None;
                s.until = None;
            }
            let moving = matches!(s.kind.as_deref(), Some("listening" | "working"));
            s.phase += 1;
            due || moving
        };
        if redraw {
            self.draw();
        }
        true
    }

    pub fn show(&self, kind: &str, text: &str, hide_after: Option<f64>, detail: &str) {
        {
            let mut s = self.state.lock().unwrap();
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
        self.draw();
    }

    pub fn level(&self, rms: f32) {
        let mut s = self.state.lock().unwrap();
        if s.levels.len() == BARS {
            s.levels.pop_front();
        }
        s.levels.push_back((rms / 0.08).sqrt().min(1.0)); // speech sits around 0.02-0.1 RMS
    }

    pub fn hide(&self) {
        self.state.lock().unwrap().kind = None;
        self.draw();
    }

    pub fn stop(&self) {
        self.state.lock().unwrap().stopped = true;
        let _one = self.painting.lock().unwrap();
        self.painter.paint(None);
        self.painter.stop();
    }

    fn look(&self) -> Option<Look> {
        let s = self.state.lock().unwrap();
        let kind = s.kind.clone()?;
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
        let shown = self.state.lock().unwrap().shown;
        if look.is_some() || shown {
            self.state.lock().unwrap().shown = look.is_some();
            self.painter.paint(look);
        }
    }

    /// Follow the app's dictation events, and say when a call looks over.
    pub fn on_event(&self, event: &Value, enabled: bool) {
        let kind = self.state.lock().unwrap().kind.clone();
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
}
