"""Windows' keyboard: every key, before any app sees it (pynput's low-level hook), and
typing into the focused window through the clipboard.

A swallowed key goes out as an unassigned one: without any, Windows takes the bare
modifiers for a tap and opens the Start menu or a menu bar, or switches the keyboard
layout.
"""

from __future__ import annotations

import time

SIDES = {0xA0: 0x10, 0xA1: 0x10, 0xA2: 0x11, 0xA3: 0x11, 0xA4: 0x12, 0xA5: 0x12, 0x5C: 0x5B}  # left/right: one
MASK = 0xE8                    # unassigned: types nothing, but Windows sees "a key was pressed"
KEY_DOWN = (0x0100, 0x0104)    # WM_KEYDOWN, WM_SYSKEYDOWN
INJECTED = 0x10 | 0x02         # LLKHF_INJECTED | LLKHF_LOWER_IL_INJECTED


class Keys:
    def __init__(self, hotkeys):
        self.hotkeys = hotkeys
        self.listener = None

    def start(self) -> None:
        from pynput import keyboard

        self.keyboard = keyboard
        self.typist = keyboard.Controller()  # sends the mask key, from the hook thread only
        self.listener = keyboard.Listener(win32_event_filter=self._filter)
        self.listener.daemon = True
        self.listener.start()

    def stop(self) -> None:
        if self.listener:
            self.listener.stop()

    def _filter(self, msg, data) -> bool:
        """Every key event, inside the hook, before any app. Swallowing raises
        (pynput's suppress_event); otherwise the key goes on to the apps. False:
        pynput's own per-key callbacks are not needed."""
        if data.flags & INJECTED:  # typed by software (our own paste too), not by the user
            return False
        vk = SIDES.get(data.vkCode, data.vkCode)
        repeat = vk in self.hotkeys.pressed
        if msg in KEY_DOWN:
            if self.hotkeys.down(vk):
                if not repeat:
                    key = self.keyboard.KeyCode.from_vk(MASK)
                    self.typist.press(key)
                    self.typist.release(key)
                self.listener.suppress_event()  # raises: the hook drops this event
        elif self.hotkeys.up(vk):
            self.listener.suppress_event()
        return False

    def paste(self, text: str) -> bool:
        """Type `text` into the focused window: through the clipboard (restored after)
        when it holds text or nothing, else key by key so an image on it survives."""
        self.hotkeys.released.wait(2.0)  # the hotkey's own keys up, or Ctrl+V lands as Ctrl+Alt+V
        Key = self.keyboard.Key
        typist = self.keyboard.Controller()
        try:
            plain, old = clipboard_text()
            if plain:
                set_clipboard_text(text)
        except OSError:
            plain = False
        if not plain:  # rich content on the clipboard, or no clipboard: type it
            typist.type(text)
            return True
        with typist.pressed(Key.ctrl):
            # V by key code: "v" is looked up in the current layout, and a Russian one has none
            typist.tap(self.keyboard.KeyCode.from_vk(0x56))
        time.sleep(0.4)  # let the app read it before the old text comes back
        if old is not None:
            try:
                set_clipboard_text(old)
            except OSError:
                pass
        return True


# ---- clipboard (Win32, text only) ------------------------------------------

CF_TEXT, CF_OEMTEXT, CF_UNICODETEXT, CF_LOCALE = 1, 7, 13, 16
TEXT_FORMATS = {CF_TEXT, CF_OEMTEXT, CF_UNICODETEXT, CF_LOCALE}
GMEM_MOVEABLE = 0x0002


def _win32():
    import ctypes
    from ctypes import wintypes

    user32 = ctypes.WinDLL("user32", use_last_error=True)
    kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
    user32.OpenClipboard.argtypes = [wintypes.HWND]
    user32.GetClipboardData.argtypes = [wintypes.UINT]
    user32.GetClipboardData.restype = wintypes.HANDLE
    user32.SetClipboardData.argtypes = [wintypes.UINT, wintypes.HANDLE]
    user32.SetClipboardData.restype = wintypes.HANDLE
    user32.EnumClipboardFormats.argtypes = [wintypes.UINT]
    user32.EnumClipboardFormats.restype = wintypes.UINT
    kernel32.GlobalAlloc.argtypes = [wintypes.UINT, ctypes.c_size_t]
    kernel32.GlobalAlloc.restype = wintypes.HGLOBAL
    kernel32.GlobalLock.argtypes = [wintypes.HGLOBAL]
    kernel32.GlobalLock.restype = ctypes.c_void_p
    kernel32.GlobalUnlock.argtypes = [wintypes.HGLOBAL]
    kernel32.GlobalFree.argtypes = [wintypes.HGLOBAL]
    kernel32.GlobalFree.restype = wintypes.HGLOBAL
    return ctypes, user32, kernel32


def _open_clipboard(user32) -> None:
    for _ in range(10):  # another app may hold it for a moment
        if user32.OpenClipboard(None):
            return
        time.sleep(0.05)
    raise OSError("the clipboard is busy")


def clipboard_text() -> tuple[bool, str | None]:
    """(holds only text or nothing, that text). False: something richer is on it
    (HTML from a browser, an image, files) that a text round trip would lose."""
    ctypes, user32, kernel32 = _win32()
    _open_clipboard(user32)
    try:
        formats, f = set(), user32.EnumClipboardFormats(0)
        while f:
            formats.add(f)
            f = user32.EnumClipboardFormats(f)
        if not formats:
            return True, None
        if not formats <= TEXT_FORMATS or CF_UNICODETEXT not in formats:
            return False, None
        handle = user32.GetClipboardData(CF_UNICODETEXT)
        pointer = kernel32.GlobalLock(handle) if handle else None
        if not pointer:
            return False, None
        try:
            return True, ctypes.wstring_at(pointer)
        finally:
            kernel32.GlobalUnlock(handle)
    finally:
        user32.CloseClipboard()


def set_clipboard_text(text: str) -> None:
    ctypes, user32, kernel32 = _win32()
    data = text.encode("utf-16-le") + b"\0\0"
    handle = kernel32.GlobalAlloc(GMEM_MOVEABLE, len(data))
    if not handle:
        raise OSError("out of memory for the clipboard")
    pointer = kernel32.GlobalLock(handle)
    if not pointer:
        kernel32.GlobalFree(handle)
        raise OSError("could not lock clipboard memory")
    ctypes.memmove(pointer, data, len(data))
    kernel32.GlobalUnlock(handle)
    try:
        _open_clipboard(user32)
    except OSError:
        kernel32.GlobalFree(handle)
        raise
    try:
        user32.EmptyClipboard()
        if not user32.SetClipboardData(CF_UNICODETEXT, handle):
            kernel32.GlobalFree(handle)  # still ours: the clipboard did not take it
            raise OSError("the clipboard refused the text")
    finally:
        user32.CloseClipboard()
