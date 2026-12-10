"""The Mac's audio devices. What the Mac plays is read through a Core Audio tap, which takes
native code and the app's own permissions: the shell does both (app/src/capture.rs), run as
`<shell> capture`, and writes the sound to its stdout.
"""

from __future__ import annotations

import json
import subprocess
import threading

import numpy as np

from . import system
from .audio import Device, Downmixer


def _shell(*args: str) -> list[str]:
    shell = system.shell()
    if shell is None:
        raise RuntimeError("Recording on a Mac takes the Subtle app: the core alone cannot")
    return [shell, "capture", *args]


def list_devices() -> tuple[list[Device], str | None, str | None]:
    """The default output and the microphones, and which are the defaults."""
    out = subprocess.run(_shell("list"), stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=20)
    if out.returncode:
        raise RuntimeError(out.stderr.strip() or "the audio devices could not be listed")
    devices, default = [], {True: None, False: None}
    for d in json.loads(out.stdout):
        device = Device(f"{'speakers' if d['loopback'] else 'mic'}:{d['name']}", d["name"], d["loopback"],
                        d["channels"], d["rate"])
        devices.append(device)
        if d["default"]:
            default[device.loopback] = device.index
    return devices, default[True], default[False]


class DeviceCapture:
    def __init__(self, device: Device, on_pcm):
        self.on_pcm = on_pcm
        # It ends when its stdin closes, so with this process too, however that ends.
        self.proc = subprocess.Popen(_shell("speakers" if device.loopback else "mic", device.name),
                                     stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        head = self.proc.stdout.readline()  # the format, once it records; nothing if it cannot
        if not head:
            why = self.proc.stderr.read().decode("utf-8", "replace").strip()
            self.stop()
            raise RuntimeError(why or "the recorder did not start")
        head = json.loads(head)
        self.mix = Downmixer(head["channels"], head["rate"])
        self.chunk = head["rate"] // 20 * head["channels"] * 4  # 50 ms of float32
        self.stopping = False
        self.thread = threading.Thread(target=self._run, name="capture", daemon=True)

    def _run(self) -> None:
        while len(data := self.proc.stdout.read(self.chunk)) == self.chunk:
            if not self.stopping and len(pcm := self.mix(np.frombuffer(data, np.float32))):
                self.on_pcm(pcm)

    def start(self) -> None:
        self.thread.start()

    def stop(self) -> None:
        self.stopping = True
        self.proc.stdin.close()
        try:
            self.proc.wait(2)
        except subprocess.TimeoutExpired:
            self.proc.kill()
            self.proc.wait()
