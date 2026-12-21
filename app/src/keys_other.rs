//! Hotkeys and typing off Windows. Under X11 and on a Mac the desktop's global shortcuts
//! (Tauri's global-shortcut plugin) say when a hotkey goes down and up; what was dictated
//! is typed through the clipboard (restored after) and a Ctrl+V or Cmd+V.
//!
//! Under Wayland no app sees the keys of another or types into it: hotkeys are shortcuts
//! the user sets in the system's settings (`subtle --dictate`, `subtle --meeting`, which
//! reach the Subtle that runs), and the text goes to the clipboard, by wl-copy, or is
//! typed by wtype where the desktop lets it (not GNOME or KDE).

use std::sync::{Mutex, OnceLock, Weak};
use std::time::Duration;

use tauri::AppHandle;
use tauri_plugin_global_shortcut::{Code, GlobalShortcutExt, Modifiers, Shortcut, ShortcutState};

use crate::borrowed::{Borrowed, Clipboard, LENT};
use crate::hotkeys::{Hotkeys, Keys};

/// The app, for its global shortcuts: set by the shell before the hotkeys start.
pub static APP: OnceLock<AppHandle> = OnceLock::new();

const COPIER: &str = "To copy what you dictate, Subtle needs wl-clipboard: install it with your system's package manager";

pub fn keys() -> Box<dyn Keys> {
    if crate::system::wayland() {
        Box::new(Wayland)
    } else {
        Box::new(Desktop::default())
    }
}

#[derive(Default)]
struct Desktop {
    registered: Mutex<Vec<Shortcut>>,
    borrowed: Borrowed,
}

/// A hotkey's virtual-key codes as a shortcut the desktop knows.
fn shortcut(keys: &std::collections::HashSet<u32>) -> Option<Shortcut> {
    let mut modifiers = Modifiers::empty();
    let mut code = None;
    for vk in keys {
        match vk {
            0x11 => modifiers |= Modifiers::CONTROL,
            0x12 => modifiers |= Modifiers::ALT,
            0x10 => modifiers |= Modifiers::SHIFT,
            0x5B => modifiers |= Modifiers::SUPER,
            0x20 => code = Some(Code::Space),
            0x70..=0x87 => code = format!("F{}", vk - 0x6F).parse().ok(),
            0x30..=0x39 => code = format!("Digit{}", char::from_u32(*vk)?).parse().ok(),
            0x41..=0x5A => code = format!("Key{}", char::from_u32(*vk)?).parse().ok(),
            _ => return None,
        }
    }
    Some(Shortcut::new((!modifiers.is_empty()).then_some(modifiers), code?))
}

impl Keys for Desktop {
    fn start(&self, hotkeys: Weak<Hotkeys>) -> Result<(), String> {
        let app = APP.get().ok_or("hotkeys need the Subtle window")?;
        let Some(h) = hotkeys.upgrade() else { return Ok(()) };
        let shortcuts = app.global_shortcut();
        let mut registered = self.registered.lock().unwrap();
        for old in registered.drain(..) {
            let _ = shortcuts.unregister(old);
        }
        let mut problems = Vec::new();
        for (name, keys) in h.combos() {
            let Some(shortcut) = shortcut(&keys) else { continue };
            let target = hotkeys.clone();
            let done = shortcuts.on_shortcut(shortcut, move |_, _, event| {
                if let Some(h) = target.upgrade() {
                    match event.state {
                        ShortcutState::Pressed => h.begin(name),
                        ShortcutState::Released => h.end(name),
                    }
                }
            });
            match done {
                Ok(()) => registered.push(shortcut),
                // another app has it: say so, the user can choose another
                Err(e) => problems.push(format!("the {name} hotkey is taken by another app ({e}): choose another in Settings")),
            }
        }
        if problems.is_empty() {
            Ok(())
        } else {
            Err(problems.join("; "))
        }
    }

    fn stop(&self) {
        if let Some(app) = APP.get() {
            for old in self.registered.lock().unwrap().drain(..) {
                let _ = app.global_shortcut().unregister(old);
            }
        }
        self.borrowed.settle();
    }

    fn reload(&self, hotkeys: Weak<Hotkeys>) {
        if let Err(e) = self.start(hotkeys.clone()) {
            if let Some(c) = hotkeys.upgrade().and_then(|h| h.controller_handle()) {
                c.set_keys_problem(Some(e));
            }
        }
    }

    fn paste(&self, _hotkeys: &Hotkeys, text: &str) -> Result<bool, String> {
        std::thread::sleep(Duration::from_millis(150)); // the hotkey's own keys up
        let (tx, rx) = std::sync::mpsc::channel();
        let (borrowed, text) = (self.borrowed.clone(), text.to_string());
        // The dictation is over once the keys are sent; this thread sees to the clipboard.
        std::thread::spawn(move || {
            let lent = arboard::Clipboard::new()
                .map_err(|e| e.to_string())
                .and_then(|mut clipboard| borrowed.lend(&mut clipboard, &text).map(|turn| (clipboard, turn)));
            let (mut clipboard, turn) = match lent {
                Ok(lent) => lent,
                Err(e) => {
                    let _ = tx.send(Err(e));
                    return;
                }
            };
            let typed = press_paste();
            let _ = tx.send(Ok(typed.is_ok())); // false: it is on the clipboard, and the pill says to paste it
            std::thread::sleep(LENT);
            borrowed.give_back(&mut clipboard, turn, typed.is_err());
            #[cfg(target_os = "linux")]
            {
                *HELD.lock().unwrap() = Some(clipboard);
            }
        });
        rx.recv().map_err(|_| "typing the text failed (see subtle.log)".to_string())?
    }
}

/// Under X11 the text on the clipboard goes when the last Clipboard of the program that put
/// it there does: this one stays as long as Subtle.
#[cfg(target_os = "linux")]
static HELD: Mutex<Option<arboard::Clipboard>> = Mutex::new(None);

/// Ctrl+V, or Cmd+V on a Mac. Keep what it returns until the app has seen the keys: under
/// X11 a layout without a V (a Russian one) has one only as long as that lives.
fn press_paste() -> Result<enigo::Enigo, String> {
    use enigo::{Direction, Enigo, Key, Keyboard, Settings};
    let mut enigo = Enigo::new(&Settings::default()).map_err(|e| e.to_string())?;
    let modifier = if cfg!(target_os = "macos") { Key::Meta } else { Key::Control };
    enigo
        .key(modifier, Direction::Press)
        .and_then(|_| enigo.key(Key::Unicode('v'), Direction::Click))
        .and_then(|_| enigo.key(modifier, Direction::Release))
        .map_err(|e| e.to_string())?;
    Ok(enigo)
}

impl Clipboard for arboard::Clipboard {
    fn text(&mut self) -> Result<Option<String>, String> {
        Ok(self.get_text().ok()) // unreadable too: there is no other way to type here
    }

    fn set(&mut self, text: &str) -> Result<(), String> {
        self.set_text(text).map_err(|e| format!("the clipboard refused the text: {e}"))
    }
}

struct Wayland;

impl Keys for Wayland {
    fn start(&self, hotkeys: Weak<Hotkeys>) -> Result<(), String> {
        if crate::harness::which("wl-copy").is_none() && crate::harness::which("wtype").is_none() {
            if let Some(c) = hotkeys.upgrade().and_then(|h| h.controller_handle()) {
                c.set_keys_problem(Some(COPIER.into()));
            }
        }
        Ok(())
    }

    fn stop(&self) {}

    /// False: not typed, `text` is on the clipboard.
    fn paste(&self, _hotkeys: &Hotkeys, text: &str) -> Result<bool, String> {
        if run("wtype", &["-"], text) {
            return Ok(true); // not as an argument, which every program could read
        }
        // X11's clipboard would not do: KDE leaves out what a window of no focus puts there.
        if !run("wl-copy", &[], text) {
            return Err(if crate::harness::which("wl-copy").is_none() { COPIER.into() } else { "the clipboard refused the text".into() });
        }
        Ok(false)
    }
}

fn run(program: &str, args: &[&str], input: &str) -> bool {
    use std::io::Write;
    use std::process::{Command, Stdio};
    if crate::harness::which(program).is_none() {
        return false;
    }
    // no pipes out: wl-copy stays, holding the clipboard
    let child = Command::new(program).args(args).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
    let Ok(mut child) = child else { return false };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(input.as_bytes());
    }
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if std::time::Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                return false;
            }
        }
    }
}
