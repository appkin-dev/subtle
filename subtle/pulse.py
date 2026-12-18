"""Ubuntu audio through PulseAudio or PipeWire's PulseAudio service."""

from __future__ import annotations

import json
import subprocess
import threading
from collections import Counter

import numpy as np

from .asr import SAMPLE_RATE
from .audio import Device


def _query(*args):
    try:
        result = subprocess.run(["pactl", "--format=json", *args], capture_output=True, timeout=4, check=True)
        return json.loads(result.stdout)
    except FileNotFoundError as e:
        raise RuntimeError("Install pulseaudio-utils to list audio devices") from e
    except (subprocess.SubprocessError, ValueError) as e:
        raise RuntimeError("Cannot reach PulseAudio. Check the desktop audio service (pipewire-pulse or PulseAudio).") from e


def devices() -> tuple[list[Device], int | None, int | None]:
    info = _query("info")
    sources = _query("list", "sources")
    sinks = _query("list", "sinks")
    monitors = {s.get("monitor_source") or s["name"] + ".monitor": s for s in sinks}
    output, mic = None, None
    found = []
    for source in sources:
        name, index = source["name"], source["index"]
        sink = monitors.get(name) or monitors.get(index)
        loopback = sink is not None or name.endswith(".monitor")
        title = (sink or source).get("description") or name
        found.append(Device(index, title, loopback, 1, SAMPLE_RATE, name))
        if loopback and ((sink or {}).get("name") or name.removesuffix(".monitor")) == info.get("default_sink_name"):
            output = index
        if not loopback and name == info.get("default_source_name"):
            mic = index
    # Identical headsets can have identical descriptions. Keep the saved label unambiguous.
    counts = Counter(d.label for d in found)
    for d in found:
        if counts[d.label] > 1:
            d.name += f" ({d.pulse_source})"
    found.sort(key=lambda d: (not d.loopback, d.index != output))
    return found, output, mic


class Capture:
    """One bounded reader per active input. The sound server resamples to 16 kHz."""

    def __init__(self, device: Device, on_pcm, on_error=None):
        self.device = device
        self.on_pcm = on_pcm
        self.on_error = on_error
        self.process = None
        self.closing = threading.Event()

    def start(self):
        try:
            self.process = subprocess.Popen(
                ["parec", f"--device={self.device.pulse_source}", "--client-name=Subtle", "--raw",
                 "--format=float32le", "--channels=1", f"--rate={SAMPLE_RATE}", "--latency-msec=50"],
                stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
        except FileNotFoundError as e:
            raise RuntimeError("Install pulseaudio-utils to capture audio") from e
        try:
            self.process.wait(timeout=0.1)
        except subprocess.TimeoutExpired:
            self.reader = threading.Thread(target=self._read, name="pulse", daemon=True)
            self.reader.start()
            return
        self.process.stdout.close()
        self.process = None
        raise RuntimeError(f"Cannot record {self.device.label}. Check that the device is still connected.")

    def _read(self):
        with self.process.stdout as stream:
            while not self.closing.is_set():
                chunk = stream.read(SAMPLE_RATE // 20 * 4)
                if not chunk:
                    break
                if len(chunk) >= 4 and not self.closing.is_set():
                    self.on_pcm(np.frombuffer(chunk, dtype="<f4", count=len(chunk) // 4))
        if not self.closing.is_set() and self.on_error:
            self.on_error(f"Audio stopped on {self.device.label}. Reconnect it and restart capture.")

    def stop(self):
        process = self.process
        if process is None:
            return
        self.closing.set()
        if process.poll() is None:
            process.terminate()
            try:
                process.wait(timeout=2)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait(timeout=2)
        self.reader.join(timeout=2)
        self.process = None
