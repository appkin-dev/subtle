"""Audio sources: what the computer plays (the meeting), microphones, both mixed,
WAV files. Every source hands 16 kHz mono float32 chunks to `on_pcm`.

Each system has its own `list_devices` and `DeviceCapture`: audio_windows.py,
audio_linux.py, audio_mac.py.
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
AGAIN_S = 1  # a device that ended by itself is tried again this often


@dataclass
class Device:
    index: int | str  # what the system calls it
    name: str
    loopback: bool
    channels: int
    rate: int

    @property
    def label(self) -> str:
        return f"{'Speakers' if self.loopback else 'Mic'}: {self.name.replace(' [Loopback]', '')}"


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


class Capture:
    """Reads a device on a thread of its own (Linux, the Mac). One that ends by itself, unplugged
    or in a new format, is taken up again, or else the system's default in its place."""

    Source = None       # Source(device): opens it. .channels, .rate; read() -> frames, None at its end;
    #                     stop(): ends a read under way, if it can; close(), from the thread that reads
    list_devices = None

    def __init__(self, device: Device, on_pcm):
        self.device = device
        self.on_pcm = on_pcm
        self.source = self.Source(device)
        self.stopping = threading.Event()
        self.thread = threading.Thread(target=self._run, name="capture", daemon=True)

    def _run(self) -> None:
        while True:
            mix = Downmixer(self.source.channels, self.source.rate)
            while not self.stopping.is_set() and (frames := self.source.read()) is not None:
                if not self.stopping.is_set() and len(pcm := mix(frames)):
                    self.on_pcm(pcm)
            self.source.close()
            if not self._again():
                return

    def _again(self) -> bool:
        while not self.stopping.wait(AGAIN_S):
            try:
                devices, speakers, mic = self.list_devices()
            except Exception:  # the sound system itself restarts
                continue
            found = {d.index: d for d in devices}
            for index in (self.device.index, speakers if self.device.loopback else mic):
                if index in found:
                    try:
                        self.source = self.Source(found[index])
                        return True
                    except Exception as e:
                        print(f"{found[index].label}: {e}")
        return False

    def start(self) -> None:
        self.thread.start()

    def stop(self) -> None:
        self.stopping.set()
        if self.thread.ident is None:  # never started
            self.source.close()
            return
        self.source.stop()
        if self.thread is not threading.current_thread():
            self.thread.join(1)  # a device that gives nothing holds its read: it ends with the next chunk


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


if sys.platform == "win32":  # last: they import Device and Downmixer from here
    from .audio_windows import DeviceCapture, list_devices
elif sys.platform == "darwin":
    from .audio_mac import DeviceCapture, list_devices
else:
    from .audio_linux import DeviceCapture, list_devices
