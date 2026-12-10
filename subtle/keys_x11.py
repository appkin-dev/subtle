"""X11's keyboard: the hotkeys, which the server keeps from the apps (a grab), and typing into
the focused window through the clipboard.
"""

from __future__ import annotations

import queue
import select
import threading
import time
from collections import deque

from Xlib import X, XK, Xatom, display, error
from Xlib.ext import xtest
from Xlib.protocol import event as xevent

from .hotkeys import ESC

MODIFIERS = {0x11: X.ControlMask, 0x10: X.ShiftMask, 0x12: X.Mod1Mask, 0x5B: X.Mod4Mask}
ALL_MODIFIERS = X.ControlMask | X.ShiftMask | X.Mod1Mask | X.Mod4Mask
LOCKS = (0, X.LockMask, X.Mod2Mask, X.LockMask | X.Mod2Mask)  # Caps Lock and Num Lock change nothing
# Where letters and digits are on the keyboard (Linux's key codes): for a layout with none of them.
PLACES = {letter: first + i for first, row in ((10, "1234567890"), (24, "qwertyuiop"), (38, "asdfghjkl"),
                                               (52, "zxcvbnm")) for i, letter in enumerate(row)}
# In what a terminal's windows are called (their class).
TERMINALS = ("term", "konsole", "console", "kgx", "kitty", "alacritty", "ghostty", "ptyxis", "tilix", "guake", "yakuake")
TAKEN = "Another app has the hotkey {}: choose another in Settings › Hotkeys"


def keycode(d, vk: int) -> int:
    """The X key code of one of hotkeys.py's keys."""
    if vk == ESC:
        return d.keysym_to_keycode(XK.XK_Escape) or 9
    if vk == 0x20:
        return d.keysym_to_keycode(XK.XK_space) or 65
    if 0x70 <= vk <= 0x87:
        return d.keysym_to_keycode(XK.XK_F1 + vk - 0x70)
    letter = chr(vk).lower()
    return d.keysym_to_keycode(ord(letter)) or PLACES[letter]


class Keys:
    def __init__(self, hotkeys):
        self.hotkeys = hotkeys
        self.stopping = threading.Event()
        self.thread = None
        self.clipboard = None

    def start(self) -> None:
        self.display = display.Display()
        self.root = self.display.screen().root
        self.escape = keycode(self.display, ESC)
        self.grabbed: dict[tuple[int, int], str] = {}  # (key code, modifiers) -> hotkey
        self.held: dict[int, str] = {}
        self.thread = threading.Thread(target=self._run, name="keys", daemon=True)
        self.thread.start()

    def stop(self) -> None:
        self.stopping.set()
        if self.thread:
            self.thread.join(1)

    def _wanted(self) -> dict[tuple[int, int], str]:
        wanted = {}
        if not self.hotkeys.controller.hotkeys_paused:  # else the UI is recording a new hotkey
            for name, combo in self.hotkeys.combos.items():
                keys = [vk for vk in combo if vk not in MODIFIERS]
                if len(keys) == 1 and (code := keycode(self.display, keys[0])):
                    wanted[code, sum(MODIFIERS[vk] for vk in combo if vk in MODIFIERS)] = name
        if self.hotkeys.dictation.listening:
            wanted[self.escape, X.AnyModifier] = "cancel"
        return wanted

    def _run(self) -> None:
        events: deque = deque()
        while not self.stopping.is_set():
            self._grab(self._wanted())
            if not self.display.pending_events():
                select.select([self.display.fileno()], [], [], 0.1)
            while self.display.pending_events():
                events.append(self.display.next_event())
            while events:
                event = events.popleft()
                if event.type == X.KeyRelease:
                    if not events:  # a held key repeats as a release and a press at the same time
                        time.sleep(0.01)
                        while self.display.pending_events():
                            events.append(self.display.next_event())
                    if events and events[0].type == X.KeyPress and (events[0].detail, events[0].time) == (
                            event.detail, event.time):
                        events.popleft()
                        continue
                self._event(event)

    def _event(self, event) -> None:
        if event.type == X.MappingNotify:
            self.display.refresh_keyboard_mapping(event)
        elif event.type == X.KeyPress:
            if event.detail == self.escape and self.hotkeys.dictation.listening:
                return self.hotkeys.cancel()
            name = self.grabbed.get((event.detail, event.state & ALL_MODIFIERS))
            if name and event.detail not in self.held:
                self.held[event.detail] = name
                self.hotkeys.begin(name)
        elif event.type == X.KeyRelease and (name := self.held.pop(event.detail, None)):
            self.hotkeys.end(name)

    def _grab(self, wanted: dict) -> None:
        if wanted == self.grabbed:
            return
        for code, mods in self.grabbed.keys() - wanted.keys():
            for lock in (0,) if mods == X.AnyModifier else LOCKS:
                self.root.ungrab_key(code, mods | lock)
        taken = None
        for code, mods in wanted.keys() - self.grabbed.keys():
            refused = error.CatchError(error.BadAccess)
            for lock in (0,) if mods == X.AnyModifier else LOCKS:
                self.root.grab_key(code, mods | lock, False, X.GrabModeAsync, X.GrabModeAsync, onerror=refused)
            self.display.sync()
            if refused.get_error() and wanted[code, mods] != "cancel":
                taken = wanted[code, mods]
        self.display.sync()
        if wanted.keys() - {(self.escape, X.AnyModifier)} != self.grabbed.keys() - {(self.escape, X.AnyModifier)}:
            controller = self.hotkeys.controller
            controller.set_keys_problem(TAKEN.format(controller.settings[f"hotkey_{taken}"].replace(
                "<", "").replace(">", "")) if taken else None)
        self.grabbed = wanted

    def paste(self, text: str) -> bool:
        """Type `text` into the focused window: through the clipboard (restored after) when
        it holds text or nothing, else key by key so an image on it survives."""
        d = display.Display()
        try:
            until = time.monotonic() + 2
            while any(d.query_keymap()) and time.monotonic() < until:
                time.sleep(0.02)  # the hotkey's own keys up, or Ctrl+V lands as Ctrl+Shift+V
            if self.clipboard is None:
                self.clipboard = Clipboard()
            plain, old = self.clipboard.get()
            if not plain:
                _type(d, text)
                return True
            self.clipboard.set(text)
            ctrl = d.keysym_to_keycode(XK.XK_Control_L) or 37
            v = d.keysym_to_keycode(XK.XK_v) or PLACES["v"]
            held = [ctrl, v] if not _in_terminal(d) else [ctrl, d.keysym_to_keycode(XK.XK_Shift_L) or 50, v]
            for code in held:
                xtest.fake_input(d, X.KeyPress, code)
            for code in reversed(held):
                xtest.fake_input(d, X.KeyRelease, code)
            d.sync()
            time.sleep(0.4)  # let the app read it before the old text comes back
            if old is not None:
                self.clipboard.set(old)
            return True
        finally:
            d.close()


def _in_terminal(d) -> bool:
    """The focused window is a terminal's: there Ctrl+V is the program's, Ctrl+Shift+V pastes."""
    active = d.screen().root.get_full_property(d.intern_atom("_NET_ACTIVE_WINDOW"), X.AnyPropertyType)
    try:
        names = d.create_resource_object("window", active.value[0]).get_wm_class() if active else None
    except error.XError:  # it has just closed
        return False
    return any(t in name.lower() for name in names or () for t in TERMINALS)


SPECIAL = {"\n": XK.XK_Return, "\t": XK.XK_Tab}


def _type(d, text: str) -> None:
    """Key by key, each character put on a key that has none for as long as it takes."""
    first, count = d.display.info.min_keycode, d.display.info.max_keycode - d.display.info.min_keycode + 1
    mapping = d.get_keyboard_mapping(first, count)
    spare = [first + i for i, syms in enumerate(mapping) if not any(syms)][-16:]
    if not spare:
        raise RuntimeError("the keyboard has no spare key to type with")
    width = len(mapping[0])
    for at in range(0, len(text), len(spare)):
        part = text[at:at + len(spare)]
        for code, char in zip(spare, part):
            sym = SPECIAL.get(char) or (ord(char) if ord(char) < 0x100 else 0x01000000 | ord(char))
            d.change_keyboard_mapping(code, [[sym] * width])
        d.sync()
        time.sleep(0.05)  # the apps hear of the new keys
        for code, _ in zip(spare, part):
            xtest.fake_input(d, X.KeyPress, code)
            xtest.fake_input(d, X.KeyRelease, code)
        d.sync()
        time.sleep(0.05)
    for code in spare:
        d.change_keyboard_mapping(code, [[0] * width])
    d.sync()


class Clipboard:
    """X11 keeps no clipboard: whoever copied hands the text over when an app pastes it. This
    does, from a thread of its own for as long as Subtle runs or until someone else copies."""

    TEXT = ("UTF8_STRING", "STRING", "TEXT", "COMPOUND_TEXT", "text/plain", "text/plain;charset=utf-8")
    ASIDE = ("TARGETS", "MULTIPLE", "TIMESTAMP", "SAVE_TARGETS", "DELETE", "INSERT_SELECTION", "INSERT_PROPERTY")
    LIMIT = 200_000  # bytes: more would not fit in one request

    def __init__(self):
        self.display = display.Display()
        self.window = self.display.screen().root.create_window(0, 0, 1, 1, 0, X.CopyFromParent)
        self.atom = self.display.intern_atom
        self.owned: str | None = None  # the text on the clipboard, while it is ours
        self.calls: queue.Queue = queue.Queue()
        threading.Thread(target=self._run, name="clipboard", daemon=True).start()

    def get(self) -> tuple[bool, str | None]:
        """(holds only text or nothing, that text). False: something richer is on it (HTML
        from a browser, an image, files) that a text round trip would lose."""
        return self._call(self._get)

    def set(self, text: str) -> None:
        self._call(lambda: self._set(text))

    def _call(self, do):
        done: queue.Queue = queue.Queue()
        self.calls.put((do, done))
        ok, result = done.get(timeout=10)
        if not ok:
            raise result
        return result

    def _run(self) -> None:
        while True:
            try:
                do, done = self.calls.get(timeout=0.02)
                try:
                    done.put((True, do()))
                except Exception as e:
                    done.put((False, e))
            except queue.Empty:
                pass
            while self.display.pending_events():
                self._event(self.display.next_event())

    def _event(self, event) -> None:
        if event.type == X.SelectionClear:
            self.owned = None
        elif event.type == X.SelectionRequest:
            prop = event.property or event.target
            names = {self.atom(n): n for n in ("TARGETS", *self.TEXT)}
            what = names.get(event.target)
            if self.owned is None or what is None:
                prop = X.NONE
            elif what == "TARGETS":
                event.requestor.change_property(prop, Xatom.ATOM, 32, list(names))
            else:
                kind = self.atom("UTF8_STRING") if what != "STRING" else Xatom.STRING
                data = self.owned.encode("utf-8" if what != "STRING" else "latin-1", "replace")
                event.requestor.change_property(prop, kind, 8, data)
            event.requestor.send_event(xevent.SelectionNotify(
                time=event.time, requestor=event.requestor, selection=event.selection, target=event.target,
                property=prop))
            self.display.flush()

    def _set(self, text: str) -> None:
        self.owned = text
        self.window.set_selection_owner(self.atom("CLIPBOARD"), X.CurrentTime)
        self.display.sync()
        if self.display.get_selection_owner(self.atom("CLIPBOARD")) != self.window:
            self.owned = None
            raise RuntimeError("the clipboard refused the text")

    def _get(self) -> tuple[bool, str | None]:
        while self.display.pending_events():  # someone else may have copied
            self._event(self.display.next_event())
        if self.owned is not None:
            return True, self.owned
        if not self.display.get_selection_owner(self.atom("CLIPBOARD")):
            return True, None
        targets = self._ask("TARGETS")
        if targets is None:
            return False, None
        kinds = {self.display.get_atom_name(t) for t in targets.value} - set(self.ASIDE)
        if not kinds:
            return True, None
        if not kinds <= set(self.TEXT):
            return False, None
        text = self._ask("UTF8_STRING" if "UTF8_STRING" in kinds else "STRING")
        if text is None or text.property_type == self.atom("INCR") or len(text.value) > self.LIMIT:
            return False, None
        return True, bytes(text.value).decode("utf-8", "replace")

    def _ask(self, target: str):
        prop = self.atom("SUBTLE")
        self.window.convert_selection(self.atom("CLIPBOARD"), self.atom(target), prop, X.CurrentTime)
        self.display.flush()
        until = time.monotonic() + 1
        while time.monotonic() < until:
            while self.display.pending_events():
                event = self.display.next_event()
                if event.type == X.SelectionNotify:
                    if not event.property:
                        return None
                    answer = self.window.get_full_property(prop, X.AnyPropertyType)
                    self.window.delete_property(prop)
                    return answer
                self._event(event)
            time.sleep(0.005)
        return None
