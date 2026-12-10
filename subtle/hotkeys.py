"""Global hotkeys: start/stop a meeting, hold-to-dictate, Escape to cancel.

Each system sees the keys in its own way, and types the text in its own (its `Keys`):
keys_windows.py, keys_mac.py, keys_x11.py. Under Wayland (keys_wayland.py) no app sees
another's keys: a shortcut the user sets in the system's settings runs `subtle --dictate`.

Where every key is seen (Windows, the Mac), the one that completes a hotkey is swallowed,
with its repeats and its release, so the focused app never gets it (no stray space in a
chat). X11 gives the app only the hotkeys it asks for.

While a full-screen app has the screen (a game: Shift+Space is walk and jump),
hotkeys are left to it unless the user turns them on there.
"""

from __future__ import annotations

import queue
import sys
import threading

from . import system
from .dictation import Dictation

# Keys are Windows' virtual-key codes everywhere; what the hotkey recorder writes:
# <ctrl>+<shift>+<space>, <alt>+m, <f9>...
NAMED = {"ctrl": 0x11, "alt": 0x12, "shift": 0x10, "cmd": 0x5B, "space": 0x20,
         **{f"f{n}": 0x6F + n for n in range(1, 25)}}
ESC = 0x1B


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
        self.keys = _keys(self)
        self.dictation = Dictation(controller, self.keys.paste)
        controller.dictation = self.dictation
        self.pressed: set[int] = set()     # keys the user holds (left and right are one)
        self.swallowed: set[int] = set()   # pressed keys the apps never saw: hide their repeats and release
        self.released = threading.Event()  # no key is down
        self.released.set()
        self.combos: dict[str, frozenset] = {}
        self.active: set[str] = set()
        # Keys must be answered at once (Windows drops slow hooks and keys stall
        # system-wide), so opening the mic etc. happens on this worker.
        self.work: queue.Queue = queue.Queue()
        threading.Thread(target=self._worker, name="hotkeys", daemon=True).start()

    def start(self) -> None:
        self.reload()
        try:
            self.keys.start()
        except Exception as e:
            self.controller.set_keys_problem(f"Hotkeys do not work here: {e}")
        self.controller.listeners.append(lambda e: e["type"] == "settings" and self.reload())

    def stop(self) -> None:
        self.keys.stop()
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

    # ---- every key, as the system shows it: True when the apps must not get it ----

    def down(self, vk: int) -> bool:
        if vk in self.pressed:  # still held: the press repeats
            return vk in self.swallowed
        self.pressed.add(vk)
        self.released.clear()
        if self._takes(vk):
            self.swallowed.add(vk)
            return True
        return False

    def up(self, vk: int) -> bool:
        self.pressed.discard(vk)
        for name in [n for n in self.active if vk in self.combos.get(n, ())]:
            self.end(name)
        if not self.pressed:
            self.released.set()
        if vk in self.swallowed:
            self.swallowed.discard(vk)
            return True
        return False

    def _takes(self, vk: int) -> bool:
        if vk == ESC and self.dictation.listening:
            self.cancel()
            return True
        if self.controller.hotkeys_paused:  # the UI is recording a new hotkey
            return False
        for name, combo in self.combos.items():
            if name not in self.active and vk in combo and combo <= self.pressed:
                if not self.controller.settings["full_screen_hotkeys"] and system.full_screen():
                    return False  # the game's keys, untouched
                self.begin(name)
                return True
        return False

    # ---- a hotkey ----

    def begin(self, name: str) -> None:
        """The hotkey went down."""
        self.active.add(name)
        if name == "meeting":
            threading.Thread(target=self.controller.toggle_meeting, daemon=True).start()
        elif self.controller.settings["dictation_mode"] == "toggle":
            self.toggle_dictation()
        else:
            self.work.put(self.dictation.press)

    def end(self, name: str) -> None:
        """It went up."""
        self.active.discard(name)
        if name == "dictation" and self.controller.settings["dictation_mode"] == "hold":
            self.work.put(self.dictation.release)

    def toggle_dictation(self) -> None:
        self.work.put(lambda: self.dictation.release() if self.dictation.listening else self.dictation.press())

    def cancel(self) -> None:
        self.work.put(self.dictation.cancel)


def _keys(hotkeys: Hotkeys):
    if sys.platform == "win32":
        from .keys_windows import Keys
    elif sys.platform == "darwin":
        from .keys_mac import Keys
    elif system.wayland():
        from .keys_wayland import Keys
    else:
        from .keys_x11 import Keys
    return Keys(hotkeys)
