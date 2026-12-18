import numpy as np

from subtle.audio import Downmixer, Mixer


def test_stereo_on_a_71_endpoint_keeps_its_level():
    # A 7.1 headset's loopback carries a stereo call in its front pair only.
    t = np.arange(48000) / 48000
    voice = (0.2 * np.sin(2 * np.pi * 220 * t)).astype(np.float32)
    frames = np.zeros((len(voice), 8), np.float32)
    frames[:, 0] = frames[:, 1] = voice
    mono = Downmixer(8, 48000)(frames.reshape(-1), last=True)
    rms = np.sqrt(np.mean(mono[1000:-1000] ** 2))
    assert abs(rms - 0.2 / np.sqrt(2)) < 0.01  # not 4x quieter


def test_silence_stays_silence():
    mono = Downmixer(2, 16000)(np.zeros(3200, np.float32), last=True)
    assert not mono.any()


class FakeSource:
    def __init__(self, on_pcm):
        self.on_pcm = on_pcm

    def start(self):
        pass

    def stop(self):
        pass


def test_mixer_keeps_mic_time_and_fills_a_silent_meeting():
    out = []
    mixer = Mixer(FakeSource, FakeSource, out.append)
    voice = np.full(800, 0.05, np.float32)
    mixer.meeting.on_pcm(voice)          # meeting audio arrives first...
    mixer.mic.on_pcm(np.zeros(800, np.float32))   # ...and leaves with the mic's chunk
    mixer.mic.on_pcm(np.zeros(800, np.float32))   # nothing playing: silence, not a gap
    assert [len(c) for c in out] == [800, 800]
    assert out[0].any() and not out[1].any()


def test_mixer_bounds_meeting_audio_waiting_for_the_mic():
    mixer = Mixer(FakeSource, FakeSource, lambda pcm: None)
    for _ in range(50):
        mixer.meeting.on_pcm(np.ones(800, np.float32))
    assert len(mixer.waiting) <= 16000 // 5


def test_a_muted_mic_is_reported_once():
    muted = []
    mixer = Mixer(FakeSource, FakeSource, lambda pcm: None, lambda: muted.append(1))
    for _ in range(50):  # 50 x 0.1 s of exact zeros
        mixer.mic.on_pcm(np.zeros(1600, np.float32))
    assert muted == [1]


def test_a_live_mic_in_a_quiet_room_is_not_muted():
    muted = []
    mixer = Mixer(FakeSource, FakeSource, lambda pcm: None, lambda: muted.append(1))
    hiss = np.full(1600, 1e-5, np.float32)
    mixer.mic.on_pcm(hiss)
    for _ in range(50):
        mixer.mic.on_pcm(np.zeros(1600, np.float32))
    assert not muted


def test_portaudio_is_never_set_up_and_torn_down_at_once(monkeypatch):
    """Pa_Initialize in one thread while another is in Pa_Terminate crashed the app."""
    import sys
    import threading
    import time
    import types

    from subtle import audio

    monkeypatch.setattr(audio, "USE_PULSE", False)
    inside, most = [0], [0]
    gate = threading.Lock()

    def busy():
        with gate:
            inside[0] += 1
            most[0] = max(most[0], inside[0])
        time.sleep(0.002)
        with gate:
            inside[0] -= 1

    class PyAudio:
        def __init__(self):
            busy()

        def terminate(self):
            busy()

        def get_host_api_info_by_type(self, kind):
            return {"index": 0, "defaultOutputDevice": 0, "defaultInputDevice": 1}

        def get_device_info_by_index(self, i):
            return {"name": f"Device {i}", "hostApi": 0, "maxInputChannels": 1, "defaultSampleRate": 16000,
                    "isLoopbackDevice": i == 0}

        def get_device_count(self):
            return 2

        def open(self, **kw):
            busy()
            return types.SimpleNamespace(start_stream=busy, is_active=lambda: False, close=busy)

    monkeypatch.setitem(sys.modules, "pyaudiowpatch", types.SimpleNamespace(
        PyAudio=PyAudio, paWASAPI=13, paFloat32=1, paContinue=0))
    mic = audio.Device(1, "Device 1", False, 1, 16000)

    def capture():
        for _ in range(10):
            cap = audio.DeviceCapture(mic, lambda pcm: None)
            cap.start()
            cap.stop()

    threads = [threading.Thread(target=lambda: [audio.list_devices() for _ in range(10)]) for _ in range(4)]
    threads.append(threading.Thread(target=capture))
    for t in threads:
        t.start()
    for t in threads:
        t.join()
    assert most[0] == 1
