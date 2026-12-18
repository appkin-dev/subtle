"""Global hotkeys: start/stop a meeting, hold-to-dictate, Escape to cancel.

A low-level keyboard hook (pynput's) sees every key before any app does. The key
that completes a hotkey is swallowed there, with its repeats and its release, so
the focused app never gets it (no stray space in a chat). An unassigned key goes
out in its place: without one, Windows takes the bare modifiers for a tap and
opens the Start menu or a menu bar, or switches the keyboard layout.

While a full-screen app has the screen (a game: Shift+Space is walk and jump),
hotkeys are left to it unless the user turns them on there.
"""

from __future__ import annotations

import queue
import sys
import threading
import time

from . import system
from .dictation import Dictation

# Virtual-key codes for what the hotkey recorder writes: <ctrl>+<shift>+<space>, <alt>+m, <f9>...
NAMED = {"ctrl": 0x11, "alt": 0x12, "shift": 0x10, "cmd": 0x5B, "space": 0x20,
         **{f"f{n}": 0x6F + n for n in range(1, 25)}}
SIDES = {0xA0: 0x10, 0xA1: 0x10, 0xA2: 0x11, 0xA3: 0x11, 0xA4: 0x12, 0xA5: 0x12, 0x5C: 0x5B}  # left/right: one
ESC = 0x1B
MASK = 0xE8                    # unassigned: types nothing, but Windows sees "a key was pressed"
KEY_DOWN = (0x0100, 0x0104)    # WM_KEYDOWN, WM_SYSKEYDOWN
INJECTED = 0x10 | 0x02         # LLKHF_INJECTED | LLKHF_LOWER_IL_INJECTED


def parse(text: str) -> frozenset[int]:
    """'<ctrl>+<shift>+<space>' -> its virtual-key codes."""
    keys = set()
    for part in text.split("+"):
        name = part.strip().strip("<>").lower()
        if name in NAMED:
            keys.add(NAMED[name])
        elif len(name) == 1 and name.isascii() and name.isalnum():
            keys.add(ord(name.upper()))  # letters and digits are their own codes
        else:
            raise ValueError(f"unknown key {part!r} in hotkey {text!r}")
    return frozenset(keys)


class Hotkeys:
    def __init__(self, controller):
        self.controller = controller
        self.dictation = Dictation(controller, self.paste)
        controller.dictation = self.dictation
        self.pressed: set[int] = set()     # keys the user holds (virtual-key codes, sides merged)
        self.swallowed: set[int] = set()   # pressed keys the apps never saw: hide their repeats and release
        self.released = threading.Event()  # no key is down
        self.released.set()
        self.combos: dict[str, frozenset] = {}
        self.active: set[str] = set()
        self.listener = None
        # The hook must return at once (Windows drops slow hooks and keys stall
        # system-wide), so opening the mic etc. happens on this worker.
        self.work: queue.Queue = queue.Queue()
        threading.Thread(target=self._worker, name="hotkeys", daemon=True).start()

    def start(self) -> None:
        if sys.platform.startswith("linux"):
            return  # the Ubuntu desktop handles shortcuts through its application actions
        from pynput import keyboard

        self.keyboard = keyboard
        self.typist = keyboard.Controller()  # sends the mask key, from the hook thread only
        self.listener = keyboard.Listener(win32_event_filter=self._filter)
        self.listener.daemon = True
        self.listener.start()
        self.reload()
        self.controller.listeners.append(lambda e: e["type"] == "settings" and self.reload())

    def stop(self) -> None:
        if self.listener:
            self.listener.stop()
        self.work.put(None)

    def _worker(self) -> None:
        while (job := self.work.get()) is not None:
            try:
                job()
            except Exception as e:
                self.controller.emit("error", message=f"Hotkey: {e}")

    def reload(self) -> None:
        combos = {}
        for name in ("meeting", "dictation"):
            try:
                combos[name] = parse(self.controller.settings[f"hotkey_{name}"])
            except ValueError:
                pass
        self.combos = combos

    def _filter(self, msg, data) -> bool:
        """Every key event, inside the hook, before any app. Swallowing raises
        (pynput's suppress_event); otherwise the key goes on to the apps. False:
        pynput's own per-key callbacks are not needed."""
        if data.flags & INJECTED:  # typed by software (our own paste too), not by the user
            return False
        vk = SIDES.get(data.vkCode, data.vkCode)
        if msg in KEY_DOWN:
            self._down(vk)
        else:
            self._up(vk)
        return False

    def _down(self, vk: int) -> None:
        repeat = vk in self.pressed
        self.pressed.add(vk)
        self.released.clear()
        if vk in self.swallowed:  # still held: Windows repeats the press
            self._swallow(vk, mask=False)
        if repeat:
            return
        if vk == ESC and self.dictation.listening:
            self.work.put(self.dictation.cancel)
            self._swallow(vk)
        if self.controller.hotkeys_paused:  # the UI is recording a new hotkey
            return
        for name, combo in self.combos.items():
            if name not in self.active and vk in combo and combo <= self.pressed:
                if not self.controller.settings["full_screen_hotkeys"] and system.full_screen():
                    return  # the game's keys, untouched
                self.active.add(name)
                self._activate(name)
                self._swallow(vk)

    def _up(self, vk: int) -> None:
        self.pressed.discard(vk)
        for name in [n for n in self.active if vk in self.combos.get(n, ())]:
            self.active.discard(name)
            if name == "dictation" and self.controller.settings["dictation_mode"] == "hold":
                self.work.put(self.dictation.release)
        if not self.pressed:
            self.released.set()
        if vk in self.swallowed:
            self.swallowed.discard(vk)
            self.listener.suppress_event()

    def _swallow(self, vk: int, mask: bool = True) -> None:
        self.swallowed.add(vk)
        if mask:
            key = self.keyboard.KeyCode.from_vk(MASK)
            self.typist.press(key)
            self.typist.release(key)
        self.listener.suppress_event()  # raises: the hook drops this event

    def _activate(self, name: str) -> None:
        if name == "meeting":
            threading.Thread(target=self.controller.toggle_meeting, daemon=True).start()
        elif self.controller.settings["dictation_mode"] == "toggle":
            self.work.put(lambda: self.dictation.release() if self.dictation.listening else self.dictation.press())
        else:
            self.work.put(self.dictation.press)

    def paste(self, text: str) -> None:
        """Type `text` into the focused window: through the clipboard (restored after)
        when it holds text or nothing, else key by key so an image on it survives."""
        if sys.platform.startswith("linux"):
            return  # the headless core displays the result on the Dictation page
        from .system import clipboard_text, set_clipboard_text

        self.released.wait(2.0)  # the hotkey's own keys up, or Ctrl+V lands as Ctrl+Alt+V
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
            return
        with typist.pressed(Key.ctrl):
            # V by key code: "v" is looked up in the current layout, and a Russian one has none
            typist.tap(self.keyboard.KeyCode.from_vk(0x56))
        time.sleep(0.4)  # let the app read it before the old text comes back
        if old is not None:
            try:
                set_clipboard_text(old)
            except OSError:
                pass
