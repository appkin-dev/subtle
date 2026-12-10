import numpy as np
import pytest

from subtle import asr, llm, models as catalog
from subtle.asr import Transcriber


class FakeModel:
    def __init__(self, path, backend):
        self.path, self.backend, self.closed = path, "CPU" if backend == "cpu" else "Vulkan", False

    def close(self):
        self.closed = True


@pytest.fixture
def loads(monkeypatch, tmp_path):
    """Every model loaded, in order; nothing real is read."""
    made = []

    def load(path, backend):
        made.append(FakeModel(path, backend))
        return made[-1]

    monkeypatch.setattr(catalog, "data_dir", lambda: tmp_path)
    monkeypatch.setattr(catalog, "ensure", lambda spec, progress=None: tmp_path / spec.file)
    monkeypatch.setattr(asr.transcribe_cpp, "Model", load)
    return made


def test_a_model_loads_when_first_used_and_only_once(loads):
    seen = []
    m = asr.Models("parakeet-ultra", "auto", lambda: seen.append(m.loading()))
    assert not m.loaded() and m.backend is None and loads == []  # nothing until it is used
    final = m.final
    assert m.final is final and len(loads) == 1 and m.loaded("final") and not m.loaded("live")
    assert final.path.endswith(catalog.BY_ID["parakeet-ultra"].file) and m.backend == "Vulkan"
    assert seen == [[catalog.BY_ID["parakeet-ultra"].name], []]  # loading, then done
    assert m.vad.backend == "CPU"  # tiny: never on the GPU


def test_close_frees_what_it_names_unless_it_is_in_use_by_then(loads):
    m = asr.Models()
    final, live = m.final, m.live
    assert not m.close("live", unless=lambda: True) and m.loaded("live")
    assert m.close("live") and live.closed and not m.loaded("live") and m.loaded("final")
    assert m.close() and final.closed and not m.loaded()
    assert m.final is not final and len(loads) == 3  # used again: loaded again


def test_a_failed_load_says_why_and_the_next_use_tries_again(loads, monkeypatch):
    m = asr.Models()
    real = asr.transcribe_cpp.Model
    monkeypatch.setattr(asr.transcribe_cpp, "Model", lambda path, backend: (_ for _ in ()).throw(
        RuntimeError("out of device memory")))
    with pytest.raises(RuntimeError):
        m.final
    assert "out of device memory" in m.error and m.loading() == [] and not m.loaded()
    monkeypatch.setattr(asr.transcribe_cpp, "Model", real)
    m.final
    assert m.error is None and m.loaded("final")


def test_a_meeting_is_still_recorded_when_the_recognizer_cannot_load():
    class Broken:
        @property
        def live(self):
            raise RuntimeError("out of device memory")

        final = live

    heard, errors = [], []
    t = Transcriber(Broken(), "en-US", [], on_partial=None, on_sentence=None, on_final=None,
                    on_audio=heard.append, on_error=errors.append)
    t.fill_gaps = False
    t.start()
    for _ in range(5):
        t.feed(np.full(1600, 0.1, np.float32))
    t.stop()
    assert sum(map(len, heard)) == 8000  # every sample reaches audio.wav
    assert any("out of device memory" in e for e in errors)


def test_the_controller_loads_on_use_and_the_idle_time_frees_everything(loads, monkeypatch, tmp_path):
    from subtle.controller import Controller

    stopped = []
    monkeypatch.setattr(llm, "stop", lambda: stopped.append(True))
    c = Controller()
    assert c.status()["models"] == "idle" and c.translator == "idle"  # nothing at start
    c.models_for_use().final
    assert c.status()["models"] == "ready" and c.status()["backend"] == "Vulkan"
    c._unload()
    assert c.status()["models"] == "idle" and loads[0].closed and stopped
