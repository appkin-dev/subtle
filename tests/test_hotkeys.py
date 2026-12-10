import queue
import types

import pytest

from subtle import hotkeys, keys_windows
from subtle.hotkeys import Hotkeys, parse

DOWN, UP = 0x100, 0x101
CTRL_L, SHIFT_L, ALT_L, SPACE, ESC = 0xA2, 0xA0, 0xA4, 0x20, 0x1B


class Swallowed(Exception):
    pass


class Controller:
    def __init__(self):
        self.settings = {"hotkey_meeting": "<ctrl>+<alt>+m", "hotkey_dictation": "<ctrl>+<shift>+<space>",
                         "dictation_mode": "hold", "full_screen_hotkeys": False}
        self.hotkeys_paused = False
        self.listeners = []

    def toggle_meeting(self):
        pass


@pytest.fixture
def hk(monkeypatch):
    monkeypatch.setattr(hotkeys, "_keys", keys_windows.Keys)
    hk = Hotkeys(Controller())
    hk.work = queue.Queue()  # jobs stay here to be checked, the worker never runs them
    hk.keys.listener = types.SimpleNamespace(suppress_event=lambda: (_ for _ in ()).throw(Swallowed()))
    hk.keys.keyboard = types.SimpleNamespace(KeyCode=types.SimpleNamespace(from_vk=lambda vk: vk))
    hk.sent = []
    hk.keys.typist = types.SimpleNamespace(press=lambda k: hk.sent.append(("down", k)),
                                      release=lambda k: hk.sent.append(("up", k)))
    hk.reload()
    return hk


def key(hk, msg, vk, injected=False):
    """True when the apps get the key, False when the hook swallows it."""
    try:
        hk.keys._filter(msg, types.SimpleNamespace(vkCode=vk, flags=0x10 if injected else 0))
        return True
    except Swallowed:
        return False


def jobs(hk):
    out = []
    while not hk.work.empty():
        out.append(hk.work.get().__name__)
    return out


def test_parse_reads_what_the_recorder_writes():
    assert parse("<ctrl>+<shift>+<space>") == {0x11, 0x10, 0x20}
    assert parse("<ctrl>+<alt>+m") == {0x11, 0x12, ord("M")}
    assert parse("<alt>+<f9>") == {0x12, 0x78}
    with pytest.raises(ValueError):
        parse("<ctrl>+<nope>")


def test_the_hotkeys_last_key_never_reaches_the_app(hk):
    assert key(hk, DOWN, CTRL_L) and key(hk, DOWN, SHIFT_L)   # modifiers pass, as for any shortcut
    assert not key(hk, DOWN, SPACE)                            # the space is swallowed...
    assert hk.sent == [("down", 0xE8), ("up", 0xE8)]           # ...and the mask key goes out instead
    assert not key(hk, DOWN, SPACE) and not key(hk, DOWN, SPACE)  # held: its repeats are swallowed too
    assert jobs(hk) == ["press"]                               # one start, not one per repeat
    assert not key(hk, UP, SPACE)                              # its release as well
    assert jobs(hk) == ["release"]                             # hold mode: letting go finishes
    assert key(hk, UP, SHIFT_L) and key(hk, UP, CTRL_L)
    assert hk.released.is_set() and len(hk.sent) == 2


def test_other_shortcuts_and_typing_pass(hk):
    assert key(hk, DOWN, CTRL_L) and key(hk, DOWN, SPACE)      # Ctrl+Space is Handy's
    assert key(hk, UP, SPACE) and key(hk, DOWN, ALT_L) and key(hk, DOWN, SPACE)  # Ctrl+Alt+Space: Claude's
    assert jobs(hk) == [] and hk.sent == []


def test_injected_keys_are_not_the_users(hk):
    assert key(hk, DOWN, CTRL_L, injected=True) and key(hk, DOWN, SHIFT_L, injected=True)
    assert key(hk, DOWN, SPACE, injected=True)                 # our own paste never triggers anything
    assert hk.pressed == set() and jobs(hk) == []


def test_escape_cancels_dictation_without_reaching_the_app(hk):
    hk.dictation.capture = object()                            # listening
    assert not key(hk, DOWN, ESC)
    assert jobs(hk) == ["cancel"]
    assert not key(hk, UP, ESC)
    hk.dictation.capture = None
    assert key(hk, DOWN, ESC) and key(hk, UP, ESC)             # not listening: Esc is the app's


def test_recording_a_new_hotkey_lets_keys_through(hk):
    hk.controller.hotkeys_paused = True
    assert key(hk, DOWN, CTRL_L) and key(hk, DOWN, SHIFT_L) and key(hk, DOWN, SPACE)
    assert jobs(hk) == []


def test_a_full_screen_game_keeps_its_keys(hk, monkeypatch):
    from subtle import system
    hk.controller.settings["hotkey_dictation"] = "<shift>+<space>"
    hk.reload()
    monkeypatch.setattr(system, "full_screen", lambda: True)
    assert key(hk, DOWN, SHIFT_L) and key(hk, DOWN, SPACE)  # walk and jump: the game gets both
    assert key(hk, UP, SPACE) and key(hk, UP, SHIFT_L)
    assert jobs(hk) == [] and hk.sent == []
    hk.controller.settings["full_screen_hotkeys"] = True  # turned on there: dictation as anywhere
    key(hk, DOWN, SHIFT_L)
    assert not key(hk, DOWN, SPACE) and jobs(hk) == ["press"]
