"""Audio sources: WASAPI loopback or PulseAudio monitors, microphones, both
mixed, WAV files. Every source hands 16 kHz mono float32 chunks to `on_pcm`.
"""

from __future__ import annotations

import sys
import threading
import time
import wave
from dataclasses import dataclass

import numpy as np
import soxr

from .asr import MAX_GAIN, SAMPLE_RATE, SPEECH_LEVEL

MAX_LAG = SAMPLE_RATE // 5  # meeting audio held back waiting for mic audio, at most
MUTED_AFTER = 3 * SAMPLE_RATE  # exact zeros this long from a mic (a live one always hisses): muted
# PortAudio's set-up and tear-down are not thread-safe: two threads in Pa_Initialize and
# Pa_Terminate at once (the UI listing devices twice, a dictation press during a meeting
# start) crash the process. Every PyAudio()/terminate and stream open/start/close goes
# through this lock; the audio callbacks themselves don't need it.
PORTAUDIO = threading.Lock()
USE_PULSE = sys.platform.startswith("linux")


@dataclass
class Device:
    index: int
    name: str
    loopback: bool
    channels: int
    rate: int
    pulse_source: str | None = None  # native name, independent of the displayed description

    @property
    def label(self) -> str:
        return f"{'Speakers' if self.loopback else 'Mic'}: {self.name.replace(' [Loopback]', '')}"


def list_devices() -> tuple[list[Device], int | None, int | None]:
    """The output monitors and inputs, plus the default monitor and microphone."""
    if USE_PULSE:
        from .pulse import devices

        return devices()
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


class Downmixer:
    """Interleaved float32 at any rate/channels -> 16 kHz mono, chunk by chunk."""

    def __init__(self, channels: int, rate: int):
        self.channels = channels
        self.resampler = soxr.ResampleStream(rate, SAMPLE_RATE, 1, dtype="float32")

    def __call__(self, frames: np.ndarray, last: bool = False) -> np.ndarray:
        frames = frames.reshape(-1, self.channels)
        # Average only the channels that carry sound: on a 7.1 headset the meeting's
        # stereo sits in 2 of 8 channels, and a plain mean makes it 12 dB quieter.
        rms = np.sqrt(np.mean(frames ** 2, axis=0))
        live = rms > 0.1 * rms.max() if rms.max() > 0 else np.ones(self.channels, bool)
        mono = frames[:, live].mean(axis=1, dtype=np.float32)
        return self.resampler.resample_chunk(mono, last=last)


def DeviceCapture(device: Device, on_pcm, on_error=None):
    """Open the same mono PCM interface on either desktop."""
    if device.pulse_source is not None:
        from .pulse import Capture

        return Capture(device, on_pcm, on_error)
    return WasapiCapture(device, on_pcm)


class WasapiCapture:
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


class SpeechLevel:
    """Gain that brings one source's speech to the level the models get. Speech
    is told from background by its energy over a slowly rising noise floor."""

    def __init__(self):
        self.level = 0.0
        self.floor = 0.0

    def __call__(self, pcm: np.ndarray) -> np.ndarray:
        rms = float(np.sqrt(np.mean(pcm ** 2))) if len(pcm) else 0.0
        if rms > 0:
            self.floor = rms if not self.floor else min(rms, self.floor * 1.002)
        if rms > max(4 * self.floor, 1e-4):
            self.level = rms if not self.level else 0.95 * self.level + 0.05 * rms
        if not self.level:
            return pcm
        return pcm * min(MAX_GAIN, max(1.0, SPEECH_LEVEL / self.level))


class Mixer:
    """The meeting's audio plus your mic as one stream. The mic never stops
    delivering, so it keeps time: meeting audio waits for it and is silence
    while nothing plays. Each source is levelled on its own first, so a quiet
    mic isn't drowned by a loud call or the other way round. `on_tracks` gets
    the two levelled parts of every mixed chunk, sample for sample, just before
    the mix itself: who spoke is told from them."""

    def __init__(self, make_meeting, make_mic, on_pcm, on_muted=lambda: None):
        self.on_pcm = on_pcm
        self.on_tracks = lambda meeting, mic: None  # set by LiveSession
        self.on_muted = on_muted    # called once if the mic's first MUTED_AFTER are exact zeros
        self.zeros = 0              # exact-zero samples from the mic so far; None once it had sound
        self.lock = threading.Lock()
        self.waiting = np.zeros(0, np.float32)
        self.levels = SpeechLevel(), SpeechLevel()
        self.meeting = make_meeting(self._meeting)
        try:
            self.mic = make_mic(self._mic)
        except Exception:
            self.meeting.stop()
            raise

    def _meeting(self, pcm: np.ndarray) -> None:
        with self.lock:
            self.waiting = np.concatenate([self.waiting, pcm])[-MAX_LAG:]

    def _mic(self, pcm: np.ndarray) -> None:
        if self.zeros is not None:
            self.zeros = None if pcm.any() else self.zeros + len(pcm)
            if self.zeros is not None and self.zeros >= MUTED_AFTER:
                self.zeros = None
                self.on_muted()
        with self.lock:
            meeting, self.waiting = self.waiting[:len(pcm)], self.waiting[len(pcm):]
        meeting = np.pad(meeting, (0, len(pcm) - len(meeting)))
        meeting, mic = self.levels[0](meeting), self.levels[1](pcm)
        self.on_tracks(meeting, mic)
        self.on_pcm(np.clip(meeting + mic, -1.0, 1.0))

    def start(self) -> None:
        try:
            self.meeting.start()
            self.mic.start()
        except Exception:
            self.stop()
            raise

    def stop(self) -> None:
        self.mic.stop()
        self.meeting.stop()


class FileCapture:
    """Plays a 16-bit PCM WAV into the pipeline, at real-time pace unless `fast`."""

    def __init__(self, path: str, on_pcm, fast: bool = False):
        with wave.open(path) as w:
            if w.getsampwidth() != 2:
                raise ValueError(f"{path}: need 16-bit PCM WAV")
            pcm = np.frombuffer(w.readframes(w.getnframes()), dtype="<i2")
            channels, rate = w.getnchannels(), w.getframerate()
        self.pcm = Downmixer(channels, rate)(pcm.astype(np.float32) / 32768.0, last=True)
        self.on_pcm = on_pcm
        self.fast = fast
        self.done = threading.Event()
        self.stopping = threading.Event()
        self.thread = threading.Thread(target=self._run, name="file", daemon=True)

    def _run(self) -> None:
        step = SAMPLE_RATE // 20
        start = time.monotonic()
        for i in range(0, len(self.pcm), step):
            if self.stopping.is_set():
                break
            self.on_pcm(self.pcm[i:i + step])
            if not self.fast:
                time.sleep(max(0.0, start + (i + step) / SAMPLE_RATE - time.monotonic()))
        self.done.set()

    def start(self) -> None:
        self.thread.start()

    def stop(self) -> None:
        self.stopping.set()
        if self.thread.is_alive():
            self.thread.join()
