//! Global hotkeys: start/stop a meeting, hold-to-dictate, Escape to cancel.
//!
//! Each system sees the keys in its own way, and types the text in its own (its `Keys`):
//! keys_windows.rs; elsewhere keys_other.rs (the desktop's global shortcuts; under
//! Wayland a shortcut the user sets in the system's settings runs `subtle --dictate`).
//!
//! Where every key is seen (Windows), the one that completes a hotkey is swallowed, with
//! its repeats and its release, so the focused app never gets it (no stray space in a
//! chat). While a full-screen app has the screen (a game: Shift+Space is walk and jump),
//! hotkeys are left to it unless the user turns them on there.

use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::Duration;

use crate::controller::Controller;
use crate::dictation::Dictation;

/// Keys are Windows' virtual-key codes everywhere; what the hotkey recorder writes:
/// <ctrl>+<shift>+<space>, <alt>+m, <f9>...
pub fn named(name: &str) -> Option<u32> {
    match name {
        "ctrl" => Some(0x11),
        "alt" => Some(0x12),
        "shift" => Some(0x10),
        "cmd" => Some(0x5B),
        "space" => Some(0x20),
        _ => name.strip_prefix('f').and_then(|n| n.parse::<u32>().ok()).filter(|n| (1..=24).contains(n)).map(|n| 0x6F + n),
    }
}

pub const ESC: u32 = 0x1B;

/// '<ctrl>+<shift>+<space>' -> its virtual-key codes.
pub fn parse(text: &str) -> Result<HashSet<u32>, String> {
    let mut keys = HashSet::new();
    for part in text.split('+') {
        let name = part.trim().trim_matches(|c| c == '<' || c == '>').to_lowercase();
        if let Some(vk) = named(&name) {
            keys.insert(vk);
        } else if name.chars().count() == 1 && name.chars().all(|c| c.is_ascii_alphanumeric()) {
            keys.insert(name.to_ascii_uppercase().chars().next().expect("a key") as u32); // letters and digits are their own codes
        } else {
            return Err(format!("unknown key {part:?} in hotkey {text:?}"));
        }
    }
    Ok(keys)
}

/// How a system sees keys and types text.
pub trait Keys: Send + Sync {
    fn start(&self, hotkeys: Weak<Hotkeys>) -> Result<(), String>;
    fn stop(&self);
    /// Type `text` into the focused window. Ok(false): not typed, it is on the clipboard.
    fn paste(&self, hotkeys: &Hotkeys, text: &str) -> Result<bool, String>;
    /// The hotkeys changed in the settings (a system that registers them registers them again).
    fn reload(&self, _hotkeys: Weak<Hotkeys>) {}
}

#[derive(Default)]
struct KeyState {
    /// keys the user holds (left and right are one)
    pressed: HashSet<u32>,
    /// pressed keys the apps never saw: hide their repeats and release
    swallowed: HashSet<u32>,
    combos: HashMap<&'static str, HashSet<u32>>,
    active: HashSet<&'static str>,
}

type Job = Box<dyn FnOnce() + Send>;

pub struct Hotkeys {
    controller: Weak<Controller>,
    pub dictation: Arc<Dictation>,
    keys: Box<dyn Keys>,
    state: Mutex<KeyState>,
    /// no key is down
    released: (Mutex<bool>, Condvar),
    /// Keys must be answered at once (Windows drops slow hooks and keys stall
    /// system-wide), so opening the mic etc. happens on this worker.
    work: Mutex<Option<Sender<Job>>>,
    me: Weak<Hotkeys>,
}

impl Hotkeys {
    pub fn new(controller: &Arc<Controller>) -> Arc<Hotkeys> {
        let hotkeys = Arc::new_cyclic(|me: &Weak<Hotkeys>| {
            let this = me.clone();
            let paste = Box::new(move |text: &str| match this.upgrade() {
                Some(h) => h.keys.paste(&h, text),
                None => Err("Subtle is quitting".into()),
            });
            let dictation = Dictation::new(controller, paste);
            Hotkeys {
                controller: Arc::downgrade(controller),
                dictation,
                keys: platform_keys(),
                state: Mutex::default(),
                released: (Mutex::new(true), Condvar::new()),
                work: Mutex::new(None),
                me: me.clone(),
            }
        });
        *controller.dictation.lock().unwrap() = Some(hotkeys.dictation.clone());
        let (tx, rx) = channel::<Job>();
        *hotkeys.work.lock().unwrap() = Some(tx);
        let weak = Arc::downgrade(controller);
        std::thread::Builder::new()
            .name("hotkeys".into())
            .spawn(move || {
                while let Ok(job) = rx.recv() {
                    if let Err(e) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job)) {
                        let message = e.downcast_ref::<String>().cloned().or_else(|| e.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_default();
                        if let Some(c) = weak.upgrade() {
                            c.emit_error(&format!("Hotkey: {message}"));
                        }
                    }
                }
            })
            .expect("hotkeys thread");
        hotkeys
    }

    fn controller(&self) -> Option<Arc<Controller>> {
        self.controller.upgrade()
    }

    #[cfg_attr(windows, allow(dead_code))]
    pub fn controller_handle(&self) -> Option<Arc<Controller>> {
        self.controller.upgrade()
    }

    pub fn start(self: &Arc<Self>) {
        self.reload();
        if let Err(e) = self.keys.start(Arc::downgrade(self)) {
            if let Some(c) = self.controller() {
                c.set_keys_problem(Some(format!("Hotkeys do not work here: {e}")));
            }
        }
        let me = Arc::downgrade(self);
        if let Some(c) = self.controller() {
            c.listen(Box::new(move |event| {
                if event["type"] == "settings" {
                    if let Some(h) = me.upgrade() {
                        h.reload();
                    }
                }
            }));
        }
    }

    pub fn stop(&self) {
        self.keys.stop();
        self.work.lock().unwrap().take();
    }

    fn submit(&self, job: Job) {
        if let Some(tx) = self.work.lock().unwrap().as_ref() {
            let _ = tx.send(job);
        }
    }

    pub fn reload(&self) {
        let Some(c) = self.controller() else { return };
        let mut combos = HashMap::new();
        for name in ["meeting", "dictation"] {
            if let Some(text) = c.settings.str(&format!("hotkey_{name}")) {
                if let Ok(keys) = parse(&text) {
                    combos.insert(name, keys);
                }
            }
        }
        self.state.lock().unwrap().combos = combos;
        self.keys.reload(self.me.clone());
    }

    /// The combinations the hotkeys are, for a system that registers them (keys_other.rs).
    #[cfg_attr(windows, allow(dead_code))]
    pub fn combos(&self) -> HashMap<&'static str, HashSet<u32>> {
        self.state.lock().unwrap().combos.clone()
    }

    /// Wait until no key is down (up to `timeout`): the hotkey's own keys up, or Ctrl+V
    /// lands as Ctrl+Alt+V.
    pub fn wait_released(&self, timeout: Duration) {
        let guard = self.released.0.lock().unwrap();
        let _ = self.released.1.wait_timeout_while(guard, timeout, |released| !*released);
    }

    pub fn is_pressed(&self, vk: u32) -> bool {
        self.state.lock().unwrap().pressed.contains(&vk)
    }

    // ---- every key, as the system shows it: true when the apps must not get it ----

    pub fn down(&self, vk: u32) -> bool {
        let mut state = self.state.lock().unwrap();
        if state.pressed.contains(&vk) {
            return state.swallowed.contains(&vk); // still held: the press repeats
        }
        state.pressed.insert(vk);
        *self.released.0.lock().unwrap() = false;
        if self.takes(&mut state, vk) {
            state.swallowed.insert(vk);
            return true;
        }
        false
    }

    pub fn up(&self, vk: u32) -> bool {
        let mut state = self.state.lock().unwrap();
        state.pressed.remove(&vk);
        let ended: Vec<&'static str> =
            state.active.iter().copied().filter(|n| state.combos.get(n).is_some_and(|c| c.contains(&vk))).collect();
        for name in ended {
            state.active.remove(name);
            self.ended(name);
        }
        if state.pressed.is_empty() {
            *self.released.0.lock().unwrap() = true;
            self.released.1.notify_all();
        }
        state.swallowed.remove(&vk)
    }

    fn takes(&self, state: &mut KeyState, vk: u32) -> bool {
        let Some(c) = self.controller() else { return false };
        if vk == ESC && self.dictation.listening() {
            self.cancel();
            return true;
        }
        if c.hotkeys_paused() {
            return false; // the UI is recording a new hotkey
        }
        let found = state
            .combos
            .iter()
            .find(|(name, combo)| !state.active.contains(*name) && combo.contains(&vk) && combo.is_subset(&state.pressed))
            .map(|(name, _)| *name);
        if let Some(name) = found {
            if !c.settings.bool("full_screen_hotkeys") && crate::system::full_screen() {
                return false; // the game's keys, untouched
            }
            state.active.insert(name);
            self.begin(name);
            return true;
        }
        false
    }

    // ---- a hotkey ----

    /// The hotkey went down.
    pub fn begin(&self, name: &str) {
        let Some(c) = self.controller() else { return };
        if name == "meeting" {
            std::thread::spawn(move || c.toggle_meeting());
        } else if c.settings.str("dictation_mode").as_deref() == Some("toggle") {
            self.toggle_dictation();
        } else {
            let d = self.dictation.clone();
            self.submit(Box::new(move || d.press()));
        }
    }

    /// It went up.
    fn ended(&self, name: &str) {
        let Some(c) = self.controller() else { return };
        if name == "dictation" && c.settings.str("dictation_mode").as_deref() != Some("toggle") {
            let d = self.dictation.clone();
            self.submit(Box::new(move || d.release()));
        }
    }

    /// A hotkey the system reported up (keys_other.rs): as `up` of its keys.
    #[cfg_attr(windows, allow(dead_code))]
    pub fn end(&self, name: &'static str) {
        self.state.lock().unwrap().active.remove(name);
        self.ended(name);
    }

    pub fn toggle_dictation(&self) {
        let d = self.dictation.clone();
        self.submit(Box::new(move || if d.listening() { d.release() } else { d.press() }));
    }

    pub fn cancel(&self) {
        let d = self.dictation.clone();
        self.submit(Box::new(move || d.cancel()));
    }
}

fn platform_keys() -> Box<dyn Keys> {
    #[cfg(windows)]
    {
        Box::new(crate::keys_windows::WindowsKeys::default())
    }
    #[cfg(not(windows))]
    {
        crate::keys_other::keys()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hotkeys_are_virtual_key_codes() {
        assert_eq!(parse("<ctrl>+<shift>+<space>").unwrap(), HashSet::from([0x11, 0x10, 0x20]));
        assert_eq!(parse("<alt>+m").unwrap(), HashSet::from([0x12, 'M' as u32]));
        assert_eq!(parse("<ctrl>+<f9>").unwrap(), HashSet::from([0x11, 0x78]));
        assert_eq!(parse("<ctrl>+7").unwrap(), HashSet::from([0x11, '7' as u32]));
        assert!(parse("<ctrl>+<hyper>").is_err());
    }
}
