"""The Mac's keyboard: every key, before any app sees it (an event tap), and typing into the
focused window through the clipboard. Both take the Accessibility permission.
"""

from __future__ import annotations

import threading
import time

import objc
import Quartz as Q
from AppKit import NSPasteboard, NSPasteboardTypeString

# The Mac's key codes -> the codes hotkeys.py speaks. They name places on the keyboard, so
# a hotkey works in any layout.
_ROWS = {
    **dict(zip((0, 1, 2, 3, 5, 4, 38, 40, 37), "ASDFGHJKL")),
    **dict(zip((12, 13, 14, 15, 17, 16, 32, 34, 31, 35), "QWERTYUIOP")),
    **dict(zip((6, 7, 8, 9, 11, 45, 46), "ZXCVBNM")),
    **dict(zip((18, 19, 20, 21, 23, 22, 26, 28, 25, 29), "1234567890")),
}
CODES = {code: ord(letter) for code, letter in _ROWS.items()}
CODES |= {code: 0x70 + i for i, code in enumerate(
    (122, 120, 99, 118, 96, 97, 98, 100, 101, 109, 103, 111, 105, 107, 113, 106, 64, 79, 80, 90))}  # F1...F20
CODES |= {49: 0x20, 53: 0x1B}  # space, Escape
MODIFIERS = {0x5B: Q.kCGEventFlagMaskCommand, 0x10: Q.kCGEventFlagMaskShift, 0x12: Q.kCGEventFlagMaskAlternate,
             0x11: Q.kCGEventFlagMaskControl}
OTHER = 0x1000                 # + a key code: a key no hotkey can have, which still counts as held
V = 9                          # where V is, but on Dvorak and the like
OURS = 0x53554254              # marks what we type, which the tap sees too
PLAIN = {"public.utf8-plain-text", "public.utf16-plain-text", "public.utf16-external-plain-text",
         "NSStringPboardType", "com.apple.traditional-mac-plain-text", "public.plain-text"}
DENIED = ("Hotkeys and typing need your permission: turn Subtle on in System Settings › Privacy & Security › "
          "Accessibility")


class Keys:
    def __init__(self, hotkeys):
        self.hotkeys = hotkeys
        self.loop = self.tap = None
        self.stopping = threading.Event()

    def start(self) -> None:
        threading.Thread(target=self._run, name="keys", daemon=True).start()

    def stop(self) -> None:
        self.stopping.set()
        if self.loop is not None:
            Q.CFRunLoopStop(self.loop)

    def _run(self) -> None:
        mask = sum(Q.CGEventMaskBit(kind) for kind in (Q.kCGEventKeyDown, Q.kCGEventKeyUp, Q.kCGEventFlagsChanged))
        asked = False
        while not self.stopping.is_set():
            self.tap = Q.CGEventTapCreate(Q.kCGSessionEventTap, Q.kCGHeadInsertEventTap,
                                          Q.kCGEventTapOptionDefault, mask, self._event, None)
            if self.tap is not None:
                break
            if not asked:
                asked = True
                Q.CGRequestPostEventAccess()  # the system's own question, with a way to the setting
                self.hotkeys.controller.set_keys_problem(DENIED)
            self.stopping.wait(3)
        if self.stopping.is_set():
            return
        self.hotkeys.controller.set_keys_problem(None)
        self.loop = Q.CFRunLoopGetCurrent()
        Q.CFRunLoopAddSource(self.loop, Q.CFMachPortCreateRunLoopSource(None, self.tap, 0), Q.kCFRunLoopCommonModes)
        Q.CGEventTapEnable(self.tap, True)
        Q.CFRunLoopRun()

    def _event(self, proxy, kind, event, _):
        """None: the apps do not get it."""
        if kind in (Q.kCGEventTapDisabledByTimeout, Q.kCGEventTapDisabledByUserInput):
            for vk in list(self.hotkeys.pressed):  # what came up meanwhile was not seen
                self.hotkeys.up(vk)
            Q.CGEventTapEnable(self.tap, True)
            return event
        if Q.CGEventGetIntegerValueField(event, Q.kCGEventSourceUserData) == OURS:
            return event
        # Every event says which modifiers are held: one let go of at the lock screen is not.
        flags = Q.CGEventGetFlags(event)
        for vk, flag in MODIFIERS.items():
            if bool(flags & flag) != (vk in self.hotkeys.pressed):
                (self.hotkeys.down if flags & flag else self.hotkeys.up)(vk)
        if kind == Q.kCGEventFlagsChanged:
            return event  # a modifier always reaches the apps: alone it does nothing there
        code = Q.CGEventGetIntegerValueField(event, Q.kCGKeyboardEventKeycode)
        vk = CODES.get(code, OTHER + code)
        swallow = self.hotkeys.down(vk) if kind == Q.kCGEventKeyDown else self.hotkeys.up(vk)
        return None if swallow else event

    def paste(self, text: str) -> bool:
        """Type `text` into the focused window: through the clipboard (restored after) when
        it holds text or nothing, else as keys so an image on it survives. False: not
        allowed to type, `text` is on the clipboard."""
        until = time.monotonic() + 2  # the hotkey's own keys up, or Cmd+V lands as Ctrl+Shift+Cmd+V
        while (Q.CGEventSourceFlagsState(Q.kCGEventSourceStateCombinedSessionState) & sum(MODIFIERS.values())
               and time.monotonic() < until):
            time.sleep(0.02)
        with objc.autorelease_pool():
            board = NSPasteboard.generalPasteboard()
            if not Q.CGPreflightPostEventAccess():
                _set(board, text)
                return False
            if not set(board.types() or ()) <= PLAIN:
                for at in range(0, len(text), 8):
                    _type(text[at:at + 8])
                    time.sleep(0.01)
                return True
            old = board.stringForType_(NSPasteboardTypeString)
            _set(board, text)
            v = _v()
            for down in (True, False):
                _post(Q.CGEventCreateKeyboardEvent(None, v, down), Q.kCGEventFlagMaskCommand)
            time.sleep(0.4)  # let the app read it before the old text comes back
            if old is not None:
                _set(board, old)
        return True


def _set(board, text: str) -> None:
    board.clearContents()
    board.setString_forType_(text, NSPasteboardTypeString)


def _v() -> int:
    """The key that, with Command, is V in the keyboard layout in use."""
    for code in (V, *range(51)):
        event = Q.CGEventCreateKeyboardEvent(None, code, True)
        Q.CGEventSetFlags(event, Q.kCGEventFlagMaskCommand)
        if Q.CGEventKeyboardGetUnicodeString(event, 4, None, None)[1].lower() == "v":
            return code
    return V  # a layout with no Latin letters: macOS takes Command's keys where they usually are


def _type(text: str) -> None:
    for down in (True, False):
        event = Q.CGEventCreateKeyboardEvent(None, 0, down)
        Q.CGEventKeyboardSetUnicodeString(event, len(text.encode("utf-16-le")) // 2, text)
        _post(event, 0)


def _post(event, flags: int) -> None:
    Q.CGEventSetFlags(event, flags)
    Q.CGEventSetIntegerValueField(event, Q.kCGEventSourceUserData, OURS)
    Q.CGEventPost(Q.kCGHIDEventTap, event)
