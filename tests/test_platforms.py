"""What differs between systems, as far as it can be tried on any of them."""

import sys
import threading
import types

import pytest

from subtle import mcp, overlay, system
from subtle.controller import Controller

linux_only = pytest.mark.skipif(sys.platform != "linux", reason="Linux's own libraries")


def ns(**values):
    return types.SimpleNamespace(**values)


@linux_only
def test_linux_lists_what_plays_and_the_microphones(monkeypatch):
    """An output is recorded through its monitor, and shown by the output's own name."""
    from subtle import audio_linux

    def source(name, description, channels=2):
        return ns(name=name, description=description, sample_spec=ns(channels=channels, rate=48000))

    class Pulse:
        def __init__(self, name):
            pass

        def __enter__(self):
            return self

        def __exit__(self, *_):
            pass

        def server_info(self):
            return ns(default_sink_name="headset", default_source_name="usb")

        def sink_list(self):
            return [ns(name="hdmi", description="TV", monitor_source_name="hdmi.monitor"),
                    ns(name="headset", description="Headset", monitor_source_name="headset.monitor")]

        def source_list(self):
            return [source("hdmi.monitor", "Monitor of TV"), source("headset.monitor", "Monitor of Headset"),
                    source("gone.monitor", "Monitor of something gone"), source("usb", "USB microphone", 1)]

    monkeypatch.setitem(sys.modules, "pulsectl", ns(Pulse=Pulse))
    devices, speakers, mic = audio_linux.list_devices()
    assert [(d.index, d.name, d.loopback) for d in devices] == [
        ("headset.monitor", "Headset", True), ("hdmi.monitor", "TV", True), ("usb", "USB microphone", False)]
    assert (speakers, mic) == ("headset.monitor", "usb")


@linux_only
def test_an_x11_hotkey_is_grabbed_where_the_layout_has_the_letter_or_else_where_it_would_be():
    pytest.importorskip("Xlib")
    from subtle import keys_x11
    from subtle.hotkeys import parse

    latin = ns(keysym_to_keycode=lambda sym: {ord("m"): 47, 0x20: 65, 0xFF1B: 9, 0xFFBE: 67}.get(sym, 0))
    cyrillic = ns(keysym_to_keycode=lambda sym: 0)  # a layout with no Latin letter
    assert keys_x11.keycode(latin, ord("M")) == 47
    assert keys_x11.keycode(cyrillic, ord("M")) == 58  # where m is on every keyboard
    assert keys_x11.keycode(latin, 0x20) == keys_x11.keycode(cyrillic, 0x20) == 65
    assert keys_x11.keycode(latin, 0x70) == 67  # F1

    controller = ns(hotkeys_paused=False)
    keys = keys_x11.Keys(ns(controller=controller, combos={"meeting": parse("<ctrl>+<alt>+m")},
                            dictation=ns(listening=False)))
    keys.display, keys.escape = latin, 9
    held = keys_x11.X.ControlMask | keys_x11.X.Mod1Mask
    assert keys._wanted() == {(47, held): "meeting"}
    keys.hotkeys.dictation.listening = True
    assert keys._wanted() == {(47, held): "meeting", (9, keys_x11.X.AnyModifier): "cancel"}
    controller.hotkeys_paused = True  # the UI is recording a new one: only Escape
    assert list(keys._wanted().values()) == ["cancel"]


def test_wayland_is_known_by_its_display(monkeypatch):
    monkeypatch.setattr(system.sys, "platform", "linux")
    monkeypatch.setenv("WAYLAND_DISPLAY", "wayland-0")
    assert system.wayland()
    monkeypatch.delenv("WAYLAND_DISPLAY")
    assert not system.wayland()


@linux_only
def test_wayland_leaves_the_text_on_the_clipboard_where_it_cannot_type(monkeypatch):
    from subtle import keys_wayland

    ran, works = [], {"wl-copy"}
    monkeypatch.setattr(keys_wayland, "_run", lambda *c, input=None: ran.append((c, input)) or c[0] in works)
    keys = keys_wayland.Keys(None)
    assert keys.paste("-n hi") is False and ran == [(("wtype", "-"), "-n hi"), (("wl-copy",), "-n hi")]
    works.add("wtype")
    assert keys.paste("hi") is True


def test_the_graphics_card_with_the_most_memory_counts_on_linux(monkeypatch):
    answers = "NVIDIA GeForce RTX 4070 Ti, 12282\nNVIDIA T400, 2048"
    monkeypatch.setattr(system, "_run", lambda *c: answers if c[0] == "nvidia-smi" else "")
    monkeypatch.setattr(system.Path, "glob", lambda *_: [])
    assert system._linux_gpu() == ("NVIDIA GeForce RTX 4070 Ti", 12282 << 20)
    answers = ""
    assert system._linux_gpu() is None


def test_a_mac_names_its_languages_and_its_chip(monkeypatch):
    monkeypatch.setattr(system.sys, "platform", "darwin")
    monkeypatch.setattr(system.platform, "machine", lambda: "arm64")
    monkeypatch.setattr(system, "_run", lambda *c: {
        "defaults": '(\n    "pl-PL",\n    "ru-PL",\n    "zh-Hans-PL"\n)', "sysctl": "Apple M4" if "cpu" in c[-1] else "25769803776",
    }[c[0]])
    assert system.preferred_languages() == ["pl-PL", "ru-PL", "zh-Hans-PL"]
    assert system.gpu.__wrapped__() == ("Apple M4", 17179869184)
    monkeypatch.setattr(system.platform, "machine", lambda: "x86_64")
    assert system.gpu.__wrapped__() is None


def test_claude_starts_the_appimage_and_not_what_is_inside_it(monkeypatch):
    monkeypatch.setattr(mcp.sys, "platform", "linux")
    monkeypatch.setenv("APPIMAGE", "/home/me/Subtle.AppImage")
    assert mcp.server_command() == {"command": "/home/me/Subtle.AppImage", "args": ["mcp"]}


def test_claude_desktops_settings_on_a_mac(monkeypatch):
    monkeypatch.setattr(mcp.sys, "platform", "darwin")
    assert mcp.desktop_config().parts[-4:] == ("Library", "Application Support", "Claude", "claude_desktop_config.json")


@pytest.mark.skipif(sys.platform == "win32", reason="Windows draws the pill itself")
def test_the_shell_is_told_what_the_pill_shows_and_when_it_goes(monkeypatch):
    monkeypatch.delenv("WAYLAND_DISPLAY", raising=False)
    sent = []
    pill = overlay.Overlay(sent.append)
    pill.start()
    pill.hide()
    assert sent == []  # nothing showed
    pill.on_event({"type": "dictation", "state": "listening"}, True)
    assert sent[-1]["type"] == "pill" and (sent[-1]["kind"], sent[-1]["text"]) == ("listening", "Listening")
    pill.on_event({"type": "dictation", "result": {"copied": True, "timings": {"total": 1}, "summary": ""}}, True)
    assert sent[-1]["kind"] == "done" and sent[-1]["text"].startswith("Copied")
    pill.stop()
    assert sent[-1]["kind"] is None
    told = len(sent)
    pill.show("done", "too late")
    assert len(sent) == told


def test_the_window_is_told_why_hotkeys_do_not_work(tmp_path, monkeypatch):
    from subtle import models

    monkeypatch.setattr(models, "data_dir", lambda: tmp_path)
    c, said = Controller(), []
    c.listeners.append(said.append)
    c.set_keys_problem("not allowed")
    c.set_keys_problem("not allowed")
    assert [e["keys_problem"] for e in said if e["type"] == "status"] == ["not allowed"]
    c.set_keys_problem(None)
    assert c.status()["keys_problem"] is None


@pytest.mark.skipif(sys.platform == "win32", reason="no such sockets there")
def test_a_mac_records_through_the_shell(monkeypatch):
    """Told on the core's stdout, the shell connects and answers: a list, or a format and samples."""
    import json
    import socket
    import struct

    import numpy as np

    from subtle import audio_mac

    closed = threading.Event()

    def shell(message):
        out = socket.socket(socket.AF_UNIX)
        out.connect(message["to"])
        if message["what"] == "list":
            out.sendall(json.dumps([
                {"name": "Headset", "loopback": True, "channels": 2, "rate": 16000, "default": True},
                {"name": "Mic", "loopback": False, "channels": 1, "rate": 16000, "default": True}]).encode() + b"\n")
        elif (message["what"], message["name"]) == ("speakers", "Headset"):
            out.sendall(json.dumps({"channels": 2, "rate": 16000}).encode() + b"\n"
                        + struct.pack("<f", 0.25) * 2 * 16000)
            out.recv(1)  # until the core has had enough
            closed.set()
        else:
            out.sendall(b'{"error": "the device is not connected"}\n')
        out.close()

    monkeypatch.setattr(system, "tell_shell", None)
    with pytest.raises(RuntimeError, match="takes the Subtle app"):
        audio_mac.list_devices()
    monkeypatch.setattr(system, "tell_shell", lambda m: threading.Thread(target=shell, args=(m,), daemon=True).start())
    devices, speakers, mic = audio_mac.list_devices()
    assert (speakers, mic) == ("speakers:Headset", "mic:Mic") and [d.loopback for d in devices] == [True, False]
    got, enough = [], threading.Event()

    def on_pcm(pcm):
        got.append(pcm)
        if sum(map(len, got)) >= 15000:
            enough.set()

    capture = audio_mac.DeviceCapture(devices[0], on_pcm)
    capture.start()
    assert enough.wait(10)
    capture.stop()
    assert closed.wait(5) and not capture.thread.is_alive()
    assert abs(float(np.mean(np.concatenate(got)[2000:10000])) - 0.25) < 0.01
    with pytest.raises(RuntimeError, match="not connected"):
        audio_mac.DeviceCapture(devices[1], on_pcm)
