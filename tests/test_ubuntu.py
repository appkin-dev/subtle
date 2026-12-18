"""Linux desktop boundaries, exercised without a real microphone or display."""

import io
import json
import subprocess
import threading
from types import SimpleNamespace

import numpy as np
import pytest

from subtle import audio, models, pulse, system
from subtle.controller import Controller


def test_default_output_is_a_monitor_and_never_appears_in_mics(tmp_path, monkeypatch):
    queries = {
        ("info",): {"default_sink_name": "headset", "default_source_name": "usb"},
        ("list", "sinks"): [
            {"name": "internal", "description": "Speakers", "monitor_source": 7},
            {"name": "headset", "description": "Headphones", "monitor_source": "monitor-99"},
        ],
        ("list", "sources"): [
            {"name": "internal.monitor", "index": 7},
            {"name": "usb", "index": 9, "description": "Mic"},
            {"name": "monitor-99", "index": 10},
            {"name": "usb2", "index": 11, "description": "Mic"},
        ],
    }

    def run(argv, **kwargs):
        assert argv[:2] == ["pactl", "--format=json"]
        assert kwargs["timeout"] and kwargs["check"]
        return SimpleNamespace(stdout=json.dumps(queries[tuple(argv[2:])]).encode())

    monkeypatch.setattr(models, "data_dir", lambda: tmp_path)
    monkeypatch.setattr(audio, "USE_PULSE", True)
    monkeypatch.setattr(pulse.subprocess, "run", run)
    app = Controller()
    app.refresh_devices()
    state = app.device_state()
    assert state["default_meeting"] == "Speakers: Headphones"
    assert state["default_mic"] == "Mic: Mic (usb)"
    assert state["mics"] == ["Mic: Mic (usb)", "Mic: Mic (usb2)"]
    assert app.devices[0].pulse_source == "monitor-99"
    assert app.dictation_mic().index == 9


def test_monitor_without_a_mic_does_not_duplicate_meeting_audio(monkeypatch):
    fixtures = iter([{"default_sink_name": "usb", "default_source_name": "usb.monitor"},
                     [{"name": "usb.monitor", "index": 2}], []])
    monkeypatch.setattr(pulse, "_query", lambda *args: next(fixtures))
    [device], default, mic = pulse.devices()
    assert device.loopback and default == device.index == 2 and mic is None


@pytest.mark.parametrize("error,message", [(FileNotFoundError(), "pulseaudio-utils"),
                                           (subprocess.TimeoutExpired("pactl", 4), "pipewire-pulse")])
def test_enumeration_is_bounded_and_explains_the_missing_service(monkeypatch, error, message):
    def fail(*args, **kwargs):
        raise error

    monkeypatch.setattr(pulse.subprocess, "run", fail)
    with pytest.raises(RuntimeError, match=message):
        pulse.devices()


class Recorder:
    def __init__(self, data, exit_code=None):
        self.stdout = io.BytesIO(data)
        self.code = exit_code

    def wait(self, timeout):
        if self.code is None:
            raise subprocess.TimeoutExpired("parec", timeout)
        return self.code

    def poll(self):
        return self.code

    def terminate(self):
        self.code = 0


def test_capture_supplies_mono_float_blocks_reports_disconnect_and_reaps_the_reader(monkeypatch):
    pcm = np.linspace(-1, 1, 1300, dtype="<f4")
    proc = Recorder(pcm.tobytes())
    device = audio.Device(4, "Headset", True, 1, 16000, "out.monitor")
    done, samples = threading.Event(), []

    def launch(argv, **kwargs):
        assert argv[0] == "parec" and "--device=out.monitor" in argv and "--raw" in argv
        assert {"--format=float32le", "--rate=16000", "--channels=1"} <= set(argv)
        assert not kwargs.get("shell")
        return proc

    monkeypatch.setattr(pulse.subprocess, "Popen", launch)
    cap = audio.DeviceCapture(device, samples.append, lambda error: done.set())
    cap.start()
    assert done.wait(2)
    cap.stop()
    cap.stop()
    assert proc.stdout.closed and proc.code == 0 and not cap.reader.is_alive()
    assert [len(chunk) for chunk in samples] == [800, 500]
    assert np.array_equal(np.concatenate(samples), pcm)


def test_failed_capture_does_not_leave_a_process_or_a_recording(monkeypatch):
    proc = Recorder(b"", 1)
    monkeypatch.setattr(pulse.subprocess, "Popen", lambda *args, **kwargs: proc)
    cap = pulse.Capture(audio.Device(3, "Missing", False, 1, 16000, "usb"), pytest.fail)
    with pytest.raises(RuntimeError, match="Cannot record"):
        cap.start()
    cap.stop()
    assert proc.stdout.closed


def test_desktop_dictation_controls(monkeypatch, tmp_path):
    monkeypatch.setattr(models, "data_dir", lambda: tmp_path)
    app = Controller()
    monkeypatch.setattr(system.sys, "platform", "linux")
    with pytest.raises(RuntimeError, match="Ubuntu"):
        app.api_dictate("start")
    events = []
    app.dictation = SimpleNamespace(press=lambda to_draft=False: events.append("draft" if to_draft else "listen"),
                                    release=lambda: events.append("finish"),
                                    cancel=lambda: events.append("cancel"))
    for action in ("start", "finish", "start_draft", "finish", "start", "cancel"):
        app.api_dictate(action)
    assert events == ["listen", "finish", "draft", "finish", "listen", "cancel"]
    with pytest.raises(ValueError):
        app.api_dictate("unknown")


def test_autostart_is_scoped_to_the_current_xdg_config(tmp_path, monkeypatch):
    monkeypatch.setenv("XDG_CONFIG_HOME", str(tmp_path))
    monkeypatch.setattr(system.sys, "platform", "linux")
    monkeypatch.setattr(system, "launcher", lambda: "/opt/A B/subtle/run.sh")
    file = tmp_path / "autostart/subtle.desktop"
    system.set_autostart(True)
    assert 'Exec="/opt/A B/subtle/run.sh" --hidden' in file.read_text()
    system.set_autostart(False)
    assert not file.exists()
