"""Preferred languages: Auto-detect picks only among them."""

from types import SimpleNamespace

import pytest

from subtle import languages
from subtle.asr import transcribe

RU_EN = ["ru-RU", "en-US"]


def test_one_preferred_language_is_the_one_spoken_unless_another_is_chosen():
    assert languages.spoken(None, []) is None
    assert languages.spoken(None, RU_EN) is None  # to be detected
    assert languages.spoken(None, ["pl-PL"]) == "pl-PL"
    assert languages.spoken(None, ["en-GB", "en-US"]) == "en-GB"  # one language, two accents
    assert languages.spoken("de-DE", ["pl-PL"]) == "de-DE"


@pytest.mark.parametrize("taken_for, preferred, spoken", [
    ("uk", ["en-US", "ru-RU"], "ru-RU"),  # the same alphabet
    ("da", ["en-US", "ru-RU"], "en-US"),
    ("da", ["ru-RU", "en-US"], "en-US"),
    ("da", ["ru-RU"], "ru-RU"),
    ("zh", ["pl-PL", "en-US"], "pl-PL"),
])
def test_the_nearest_preferred_language(taken_for, preferred, spoken):
    assert languages.nearest(taken_for, preferred) == spoken


class Model:
    """Detects `detects`; asked for a language, writes in that one and reports none, as Qwen3-ASR does."""

    def __init__(self, detects, speaks=("en", "ru", "da")):
        self.detects, self.asked = detects, []
        self.capabilities = SimpleNamespace(languages=speaks, max_timestamp_kind="none", max_audio_ms=0)

    def supports(self, feature):
        return False

    def run(self, pcm, timestamps, language=None):
        self.asked.append(language)
        return SimpleNamespace(text=f"In {language or self.detects}.", words=[],
                               language="" if language else self.detects)


def heard(model, lang, preferred):
    [s] = transcribe(model, model, [0.0] * 16000, lang, [], 0, preferred)
    return s.text, s.lang, model.asked


@pytest.mark.parametrize("detects, lang, preferred, got", [
    ("da", None, [], ("In da.", "da", [None])),                      # any language will do
    ("ru", None, RU_EN, ("In ru.", "ru", [None])),
    ("da", None, RU_EN, ("In en.", "en-US", [None, "en"])),          # not one of them: heard again
    ("da", "ru-RU", ["en-US"], ("In ru.", "ru-RU", ["ru"])),         # a chosen language is not second-guessed
    ("da", None, ["ja-JP"], ("In da.", "da", [None])),               # the model cannot hear the preferred one
    ("", None, RU_EN, ("In .", None, [None])),                       # it does not say what it heard (Parakeet)
])
def test_a_model_that_hears_another_language_listens_again(detects, lang, preferred, got):
    assert heard(Model(detects), lang, preferred) == got


def test_a_dictation_is_in_the_only_preferred_language(monkeypatch):
    import numpy as np

    from subtle import dictation
    from test_rules import FakeController

    asked = []
    monkeypatch.setattr(dictation, "transcribe", lambda session, model, pcm, lang, *a: (
        asked.append((lang, a[-1])) or [SimpleNamespace(text="start the server", lang=lang)]))
    monkeypatch.setattr(dictation.llm, "chosen", lambda: False)
    got = dictation.Dictation(FakeController(preferred_languages=["en-US"]), None).run(np.full(16000, 0.1, np.float32))
    assert asked == [("en-US", ["en-US"])] and got["lang"] == "en-US" and got["typed"] == "start the server"


def test_the_preferred_languages_change_during_a_meeting(monkeypatch, tmp_path):
    from subtle import models
    from subtle.controller import Controller

    monkeypatch.setattr(models, "data_dir", lambda: tmp_path)
    c = Controller()
    c.session = SimpleNamespace(asr=SimpleNamespace(language=None, preferred=[]))
    c.api_settings({"preferred_languages": RU_EN})
    assert c.session.asr.preferred == RU_EN and c.api_state()["settings"]["preferred_languages"] == RU_EN
