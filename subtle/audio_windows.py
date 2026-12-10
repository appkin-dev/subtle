"""Windows' audio devices, through WASAPI: what the speakers play (loopback) and microphones."""

from __future__ import annotations

import threading

import numpy as np

from .audio import Device, Downmixer

# PortAudio's set-up and tear-down are not thread-safe: two threads in Pa_Initialize and
# Pa_Terminate at once (the UI listing devices twice, a dictation press during a meeting
# start) crash the process. Every PyAudio()/terminate and stream open/start/close goes
# through this lock; the audio callbacks themselves don't need it.
PORTAUDIO = threading.Lock()


def list_devices() -> tuple[list[Device], int | None, int | None]:
    """WASAPI loopback + input devices, the default speakers' loopback and Windows'
    default recording device: the mic you set up, the one calls use too."""
    import pyaudiowpatch as pyaudio  # Windows-only fork of PyAudio with WASAPI loopback

    with PORTAUDIO:
        return _list(pyaudio)


def _list(pyaudio) -> tuple[list[Device], int | None, int | None]:
    pa = pyaudio.PyAudio()
    try:
        wasapi = pa.get_host_api_info_by_type(pyaudio.paWASAPI)
        default_out = pa.get_device_info_by_index(wasapi["defaultOutputDevice"])["name"]
        default_mic = wasapi["defaultInputDevice"]
        devices, default = [], None
        for i in range(pa.get_device_count()):
            info = pa.get_device_info_by_index(i)
            if info["hostApi"] != wasapi["index"] or info["maxInputChannels"] < 1:
                continue
            dev = Device(i, info["name"], bool(info.get("isLoopbackDevice")),
                         int(info["maxInputChannels"]), int(info["defaultSampleRate"]))
            devices.append(dev)
            if dev.loopback and default is None and dev.name.startswith(default_out):
                default = i
        devices.sort(key=lambda d: (not d.loopback, d.index != default))
        mic = default_mic if any(d.index == default_mic for d in devices) else None
        return devices, default, mic
    finally:
        pa.terminate()


class DeviceCapture:
    def __init__(self, device: Device, on_pcm):
        import pyaudiowpatch as pyaudio

        self.on_pcm = on_pcm
        self.mix = Downmixer(device.channels, device.rate)
        with PORTAUDIO:
            self.pa = pyaudio.PyAudio()
            try:
                self.stream = self.pa.open(
                    format=pyaudio.paFloat32,
                    channels=device.channels,
                    rate=device.rate,
                    input=True,
                    input_device_index=device.index,
                    frames_per_buffer=device.rate // 20,  # 50 ms
                    stream_callback=self._callback,
                    start=False,
                )
            except Exception:
                self.pa.terminate()  # a PyAudio left open freezes PortAudio's device list
                raise
        self.paContinue = pyaudio.paContinue

    def _callback(self, data, frame_count, time_info, status):
        pcm = self.mix(np.frombuffer(data, dtype=np.float32))
        if len(pcm):
            self.on_pcm(pcm)
        return None, self.paContinue

    def start(self) -> None:
        with PORTAUDIO:
            self.stream.start_stream()

    def stop(self) -> None:
        with PORTAUDIO:
            if self.pa is None:
                return  # already stopped
            if self.stream.is_active():
                self.stream.stop_stream()
            self.stream.close()
            self.pa.terminate()
            self.pa = None
