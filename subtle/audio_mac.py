"""The Mac's audio devices. What the Mac plays is read through a Core Audio tap, which takes
native code and the app's own permissions: the shell does both (app/src/capture.rs). Asked
for a sound, it connects to a socket of ours and sends it there.
"""

from __future__ import annotations

import json
import os
import socket
import tempfile

import numpy as np

from . import system
from .audio import Capture, Device

ANSWER_S = 20    # the shell connects at once; a list takes it moments
ALLOW_S = 120    # a first recording waits for the user to allow it


class _Sound:
    """The shell's answer: a line of JSON (`head`), then what is in `file`."""

    def __init__(self, timeout: float, **asked):
        if system.tell_shell is None:
            raise RuntimeError("Recording on a Mac takes the Subtle app: the core alone cannot")
        with tempfile.TemporaryDirectory(prefix="subtle-") as folder:  # the user's alone
            path = os.path.join(folder, "s")
            with socket.socket(socket.AF_UNIX) as server:
                server.bind(path)
                server.listen(1)
                server.settimeout(ANSWER_S)
                system.tell_shell({"type": "sound", "to": path, **asked})
                try:
                    self.socket, _ = server.accept()
                except TimeoutError:
                    raise RuntimeError("the sound did not start") from None
        self.socket.settimeout(timeout)
        self.file = self.socket.makefile("rb")
        try:
            self.head = json.loads(self.file.readline() or '{"error": "the sound did not start"}')
            if isinstance(self.head, dict) and "error" in self.head:
                raise RuntimeError(self.head["error"])
        except TimeoutError:
            self.close()
            raise RuntimeError("the sound did not start: is Subtle allowed to record it?") from None
        except BaseException:
            self.close()
            raise
        self.socket.settimeout(None)

    def close(self) -> None:
        try:
            self.socket.shutdown(socket.SHUT_RDWR)  # ends a read under way
        except OSError:  # the shell has closed it
            pass
        self.socket.close()


def list_devices() -> tuple[list[Device], str | None, str | None]:
    """The outputs and the microphones, and which are the defaults."""
    sound = _Sound(ANSWER_S, what="list")
    sound.close()
    devices, default = [], {True: None, False: None}
    for d in sound.head:
        device = Device(f"{'speakers' if d['loopback'] else 'mic'}:{d['name']}", d["name"], d["loopback"],
                        d["channels"], d["rate"])
        devices.append(device)
        if d["default"]:
            default[device.loopback] = device.index
    return devices, default[True], default[False]


class _Source(_Sound):
    def __init__(self, device: Device):
        super().__init__(ALLOW_S, what="speakers" if device.loopback else "mic", name=device.name)
        self.channels, self.rate = self.head["channels"], self.head["rate"]
        self.chunk = self.rate // 20 * self.channels * 4  # 50 ms of float32

    def read(self) -> np.ndarray | None:
        try:
            data = self.file.read(self.chunk)
        except (OSError, ValueError):  # closed here
            return None
        return np.frombuffer(data, np.float32) if len(data) == self.chunk else None

    def stop(self) -> None:
        self.close()


class DeviceCapture(Capture):
    Source = _Source
    list_devices = staticmethod(list_devices)
