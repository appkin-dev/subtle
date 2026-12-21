//! Windows' keyboard: every key, before any app sees it (a low-level keyboard hook), and
//! typing into the focused window through the clipboard.
//!
//! A swallowed key goes out as an unassigned one: without any, Windows takes the bare
//! modifiers for a tap and opens the Start menu or a menu bar, or switches the keyboard
//! layout.

use std::sync::{Mutex, Weak};
use std::time::Duration;

use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HINSTANCE, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, EnumClipboardFormats, GetClipboardData, OpenClipboard, SetClipboardData};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetMessageW, PostThreadMessageW, SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx,
    KBDLLHOOKSTRUCT, LLKHF_INJECTED, LLKHF_LOWER_IL_INJECTED, MSG, WH_KEYBOARD_LL, WM_KEYDOWN, WM_QUIT, WM_SYSKEYDOWN,
};

use crate::borrowed::{Borrowed, Clipboard, LENT};
use crate::hotkeys::{Hotkeys, Keys};

/// left/right: one
fn sides(vk: u32) -> u32 {
    match vk {
        0xA0 | 0xA1 => 0x10,
        0xA2 | 0xA3 => 0x11,
        0xA4 | 0xA5 => 0x12,
        0x5C => 0x5B,
        other => other,
    }
}

/// unassigned: types nothing, but Windows sees "a key was pressed"
const MASK: u16 = 0xE8;
const VK_CONTROL: u16 = 0x11;
const VK_V: u16 = 0x56;
const VK_RETURN: u16 = 0x0D;

static TARGET: Mutex<Option<Weak<Hotkeys>>> = Mutex::new(None);

#[derive(Default)]
pub struct WindowsKeys {
    thread: Mutex<Option<u32>>,
    borrowed: Borrowed,
}

impl Keys for WindowsKeys {
    fn start(&self, hotkeys: Weak<Hotkeys>) -> Result<(), String> {
        *TARGET.lock().unwrap() = Some(hotkeys);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("keyboard-hook".into())
            .spawn(move || unsafe {
                let module = GetModuleHandleW(None).ok().map(|m| HINSTANCE(m.0));
                let hook = match SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook), module, 0) {
                    Ok(hook) => hook,
                    Err(e) => {
                        let _ = tx.send(Err(e.to_string()));
                        return;
                    }
                };
                let _ = tx.send(Ok(GetCurrentThreadId()));
                let mut msg = MSG::default();
                while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                let _ = UnhookWindowsHookEx(hook);
            })
            .map_err(|e| e.to_string())?;
        let thread = rx.recv_timeout(Duration::from_secs(5)).map_err(|e| e.to_string())??;
        *self.thread.lock().unwrap() = Some(thread);
        Ok(())
    }

    fn stop(&self) {
        if let Some(thread) = self.thread.lock().unwrap().take() {
            unsafe {
                let _ = PostThreadMessageW(thread, WM_QUIT, WPARAM(0), LPARAM(0));
            }
        }
        TARGET.lock().unwrap().take();
        self.borrowed.settle();
    }

    /// Type `text` into the focused window: through the clipboard (restored after) when it
    /// holds text or nothing, else key by key so an image on it survives.
    fn paste(&self, hotkeys: &Hotkeys, text: &str) -> Result<bool, String> {
        hotkeys.wait_released(Duration::from_secs(2)); // the hotkey's own keys up, or Ctrl+V lands as Ctrl+Alt+V
        let Ok(turn) = self.borrowed.lend(&mut TextClipboard, text) else {
            // rich content on the clipboard, or no clipboard: type it
            type_text(text);
            return Ok(true);
        };
        // V by key code: "v" is looked up in the current layout, and a Russian one has none
        send(&[key(VK_CONTROL, false), key(VK_V, false), key(VK_V, true), key(VK_CONTROL, true)]);
        let borrowed = self.borrowed.clone();
        std::thread::spawn(move || {
            std::thread::sleep(LENT);
            borrowed.give_back(&mut TextClipboard, turn, false);
        });
        Ok(true)
    }
}

/// Every key event, inside the hook, before any app: swallowed (1) or passed on.
unsafe extern "system" fn hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 {
        let data = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
        // typed by software (our own paste too), not by the user
        let injected = data.flags.0 & (LLKHF_INJECTED.0 | LLKHF_LOWER_IL_INJECTED.0) != 0;
        let target = TARGET.lock().ok().and_then(|t| t.as_ref().and_then(Weak::upgrade));
        if let (false, Some(hotkeys)) = (injected, target) {
            let vk = sides(data.vkCode);
            let message = wparam.0 as u32;
            let repeat = hotkeys.is_pressed(vk);
            if message == WM_KEYDOWN || message == WM_SYSKEYDOWN {
                if hotkeys.down(vk) {
                    if !repeat {
                        send(&[key(MASK, false), key(MASK, true)]);
                    }
                    return LRESULT(1);
                }
            } else if hotkeys.up(vk) {
                return LRESULT(1);
            }
        }
    }
    CallNextHookEx(None, code, wparam, lparam)
}

fn key(vk: u16, up: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT { wVk: VIRTUAL_KEY(vk), wScan: 0, dwFlags: if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) }, time: 0, dwExtraInfo: 0 },
        },
    }
}

fn unicode(unit: u16, up: bool) -> INPUT {
    let flags = if up { KEYEVENTF_UNICODE | KEYEVENTF_KEYUP } else { KEYEVENTF_UNICODE };
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VIRTUAL_KEY(0), wScan: unit, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
    }
}

fn send(inputs: &[INPUT]) {
    unsafe {
        SendInput(inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

/// Key by key, as characters: whatever the keyboard layout.
fn type_text(text: &str) {
    let mut inputs = Vec::new();
    for c in text.chars() {
        match c {
            '\r' => {}
            '\n' => inputs.extend([key(VK_RETURN, false), key(VK_RETURN, true)]),
            c => {
                let mut units = [0u16; 2];
                for unit in c.encode_utf16(&mut units).iter() {
                    inputs.extend([unicode(*unit, false), unicode(*unit, true)]);
                }
            }
        }
    }
    for chunk in inputs.chunks(64) {
        send(chunk);
        std::thread::sleep(Duration::from_millis(2));
    }
}

// ---- clipboard (text only) ------------------------------------------------------

const CF_TEXT: u32 = 1;
const CF_OEMTEXT: u32 = 7;
const CF_UNICODETEXT: u32 = 13;
const CF_LOCALE: u32 = 16;

struct TextClipboard;

impl Clipboard for TextClipboard {
    fn text(&mut self) -> Result<Option<String>, String> {
        match clipboard_text()? {
            (true, text) => Ok(text),
            (false, _) => Err("it holds something other than text".into()),
        }
    }

    fn set(&mut self, text: &str) -> Result<(), String> {
        set_clipboard_text(text)
    }
}

fn open_clipboard() -> Result<(), String> {
    for _ in 0..10 {
        // another app may hold it for a moment
        if unsafe { OpenClipboard(None) }.is_ok() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Err("the clipboard is busy".into())
}

/// (holds only text or nothing, that text). False: something richer is on it (HTML
/// from a browser, an image, files) that a text round trip would lose.
pub fn clipboard_text() -> Result<(bool, Option<String>), String> {
    open_clipboard()?;
    let result = unsafe {
        let mut formats = Vec::new();
        let mut f = EnumClipboardFormats(0);
        while f != 0 {
            formats.push(f);
            f = EnumClipboardFormats(f);
        }
        if formats.is_empty() {
            (true, None)
        } else if !formats.iter().all(|f| [CF_TEXT, CF_OEMTEXT, CF_UNICODETEXT, CF_LOCALE].contains(f)) || !formats.contains(&CF_UNICODETEXT) {
            (false, None)
        } else {
            match GetClipboardData(CF_UNICODETEXT) {
                Ok(handle) if !handle.0.is_null() => {
                    let global = HGLOBAL(handle.0);
                    let pointer = GlobalLock(global) as *const u16;
                    if pointer.is_null() {
                        (false, None)
                    } else {
                        let mut len = 0;
                        while *pointer.add(len) != 0 {
                            len += 1;
                        }
                        let text = String::from_utf16_lossy(std::slice::from_raw_parts(pointer, len));
                        let _ = GlobalUnlock(global);
                        (true, Some(text))
                    }
                }
                _ => (false, None),
            }
        }
    };
    unsafe {
        let _ = CloseClipboard();
    }
    Ok(result)
}

pub fn set_clipboard_text(text: &str) -> Result<(), String> {
    let data: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let handle = GlobalAlloc(GMEM_MOVEABLE, data.len() * 2).map_err(|_| "out of memory for the clipboard".to_string())?;
        let pointer = GlobalLock(handle) as *mut u16;
        if pointer.is_null() {
            let _ = GlobalFree(Some(handle));
            return Err("could not lock clipboard memory".into());
        }
        std::ptr::copy_nonoverlapping(data.as_ptr(), pointer, data.len());
        let _ = GlobalUnlock(handle);
        if let Err(e) = open_clipboard() {
            let _ = GlobalFree(Some(handle));
            return Err(e);
        }
        let _ = EmptyClipboard();
        let set = SetClipboardData(CF_UNICODETEXT, Some(HANDLE(handle.0)));
        let _ = CloseClipboard();
        if set.is_err() {
            let _ = GlobalFree(Some(handle)); // still ours: the clipboard did not take it
            return Err("the clipboard refused the text".into());
        }
    }
    Ok(())
}
