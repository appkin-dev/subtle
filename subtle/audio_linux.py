"""Linux's audio devices, through PulseAudio (or PipeWire in its place): what the speakers
play is the "monitor" of their output. Listed by pulsectl, read by libpulse's simple API.
"""

from __future__ import annotations

import ctypes

import numpy as np

from .audio import Capture, Device

RECORD = 2          # PA_STREAM_RECORD
FLOAT32LE = 5       # PA_SAMPLE_FLOAT32LE
DEFAULT = 0xFFFFFFFF  # a buffer size left to the server


class _Spec(ctypes.Structure):  # pa_sample_spec
    _fields_ = [("format", ctypes.c_int), ("rate", ctypes.c_uint32), ("channels", ctypes.c_uint8)]


class _Buffer(ctypes.Structure):  # pa_buffer_attr
    _fields_ = [(name, ctypes.c_uint32) for name in ("maxlength", "tlength", "prebuf", "minreq", "fragsize")]


_lib = None


def _pulse():
    global _lib
    if _lib is None:
        try:
            lib = ctypes.CDLL("libpulse-simple.so.0")
        except OSError as e:
            raise RuntimeError(f"Recording needs PulseAudio's library, libpulse ({e})") from None
        lib.pa_simple_new.restype = ctypes.c_void_p
        lib.pa_simple_new.argtypes = [ctypes.c_char_p, ctypes.c_char_p, ctypes.c_int, ctypes.c_char_p, ctypes.c_char_p,
                                      ctypes.POINTER(_Spec), ctypes.c_void_p, ctypes.POINTER(_Buffer),
                                      ctypes.POINTER(ctypes.c_int)]
        lib.pa_simple_read.argtypes = [ctypes.c_void_p, ctypes.c_void_p, ctypes.c_size_t, ctypes.POINTER(ctypes.c_int)]
        lib.pa_simple_free.argtypes = [ctypes.c_void_p]
        lib.pa_strerror.restype = ctypes.c_char_p
        lib.pa_strerror.argtypes = [ctypes.c_int]
        _lib = lib
    return _lib


def list_devices() -> tuple[list[Device], str | None, str | None]:
    """The outputs' monitors and the inputs, the default output's monitor and the default input."""
    import pulsectl

    with pulsectl.Pulse("subtle-devices") as pulse:
        server = pulse.server_info()
        sinks = {s.monitor_source_name: s for s in pulse.sink_list()}
        devices = []
        for source in pulse.source_list():
            sink = sinks.get(source.name)
            if sink is None and source.name.endswith(".monitor"):
                continue  # of no output that is here
            spec = source.sample_spec
            devices.append(Device(source.name, (sink or source).description, sink is not None, spec.channels, spec.rate))
    speakers = next((m for m, s in sinks.items() if s.name == server.default_sink_name), None)
    devices.sort(key=lambda d: (not d.loopback, d.index != speakers))
    mic = next((d.index for d in devices if not d.loopback and d.index == server.default_source_name), None)
    return devices, speakers, mic


class _Source:
    def __init__(self, device: Device):
        self.channels, self.rate = device.channels, device.rate
        self.chunk = self.rate // 20 * self.channels  # 50 ms
        error = ctypes.c_int()
        self.pulse = _pulse().pa_simple_new(
            None, b"Subtle", RECORD, str(device.index).encode(), b"Recording",
            ctypes.byref(_Spec(FLOAT32LE, self.rate, self.channels)), None,
            ctypes.byref(_Buffer(DEFAULT, DEFAULT, DEFAULT, DEFAULT, self.chunk * 4)), ctypes.byref(error))
        if not self.pulse:
            raise RuntimeError(_pulse().pa_strerror(error.value).decode())

    def read(self) -> np.ndarray | None:
        data = np.empty(self.chunk, np.float32)
        failed = _pulse().pa_simple_read(self.pulse, data.ctypes.data, data.nbytes, None) < 0
        return None if failed else data  # the device is gone

    def stop(self) -> None:
        pass  # a read ends with the next chunk

    def close(self) -> None:
        _pulse().pa_simple_free(self.pulse)


class DeviceCapture(Capture):
    Source = _Source
    list_devices = staticmethod(list_devices)
