"""The first start: the welcome's two questions, what waits for them, and what is asked once."""

import json
import threading
import urllib.parse

import pytest

from subtle import controller as app, languages, llm, models, settings, store
from subtle.controller import Controller

from fakes import choose


@pytest.fixture(autouse=True)
def data(tmp_path, monkeypatch):
    monkeypatch.setattr(models, "data_dir", lambda: tmp_path)
    monkeypatch.setenv("APPDATA", str(tmp_path / "AppData"))
    return tmp_path


def test_a_new_install_asks_and_chooses_no_language_model_until_then(data):
    c = Controller()
    s = c.settings.snapshot()
    assert (s["welcome_done"], s["target_language"], s["llm_provider"]) == (False, None, "none")
    assert not llm.chosen() and c.status()["translator"] == "none"


def test_a_change_before_the_welcome_does_not_skip_it(data):
    Controller().api_settings({"on_top": True})
    assert json.loads((data / "settings.json").read_text())["welcome_done"] is False
    assert Controller().settings["welcome_done"] is False


def test_an_install_from_before_the_welcome_keeps_what_it_had(data):
    (data / "settings.json").write_text(json.dumps({"dictation_style": "exact"}))
    c = Controller()
    assert c.settings["welcome_done"] and c.settings["target_language"] == "ru" and llm.local()
    saved = json.loads((data / "settings.json").read_text())
    assert saved == {"dictation_style": "exact", "target_language": "ru", "llm_provider": "local", "welcome_done": True}


def test_a_locked_settings_file_does_not_stop_the_start(data, monkeypatch):
    (data / "settings.json").write_text(json.dumps({"dictation_style": "exact"}))

    def locked(self, target):
        raise PermissionError("in use by another process")

    monkeypatch.setattr(type(data), "replace", locked)
    s = settings.Settings()
    assert s["welcome_done"] and s["target_language"] == "ru"  # in memory, written with the next change


def test_one_that_had_chosen_keeps_its_choice(data):
    (data / "settings.json").write_text(json.dumps({"target_language": None, "llm_provider": "openai"}))
    s = Controller().settings.snapshot()
    assert (s["welcome_done"], s["target_language"], s["llm_provider"]) == (True, None, "openai")


def test_answering_gemma_fetches_it_after_the_speech_models(data, monkeypatch):
    c = Controller()
    fetched = threading.Event()
    monkeypatch.setattr(llm, "downloaded", lambda: False)
    monkeypatch.setattr(c, "_fetch_llm", fetched.set)
    c.fetching = 1  # the speech models are still coming: _fetch gets Gemma once they are here
    c.api_settings({"target_language": "pl", "llm_provider": "local", "welcome_done": True})
    assert llm.local() and not fetched.wait(0.2)
    c.fetching = 0
    c.api_settings({"llm_provider": "none"})
    c.api_settings({"llm_provider": "local"})
    assert fetched.wait(5) and c.translator == "idle"


def test_the_speech_models_come_first_and_gemma_only_when_chosen(data, monkeypatch):
    c = Controller()
    order = []
    monkeypatch.setattr(models, "ensure", lambda spec, progress: order.append(spec.id))
    monkeypatch.setattr(llm, "downloaded", lambda: False)
    c._fetch_llm = lambda: pytest.fail("Gemma was downloaded before it was chosen")
    c._fetch()
    assert order == [models.DEFAULT_FINAL, models.VAD, models.LIVE, models.DIAR] and not c.fetching


def test_a_meeting_or_file_without_a_language_model_is_not_translated_and_says_so(data):
    c = Controller()
    events = []
    c.listeners.append(events.append)
    assert c._target("ru", "This meeting") is None
    assert events[-1] == {"type": "error", "message": f"This meeting is not translated: {llm.NOT_CHOSEN}"}
    c.api_settings({"llm_provider": "local"})
    assert c._target("ru", "This meeting") == "ru"


def test_no_notes_without_a_language_model(data, monkeypatch):
    store.create_session("s", "meeting", "2026-12-06T10:00:00", "Subtle meeting", str(data / "s"))
    c = Controller()
    c._write_notes = lambda session: pytest.fail("notes were queued")
    c._auto_notes("s")  # after Stop: quietly none
    with pytest.raises(RuntimeError, match="Settings › Language model"):
        c.api_notes("s")


def test_dictation_waits_for_its_speech_model_and_says_how_far(data):
    choose(data)
    c = Controller()
    final = models.BY_ID[models.DEFAULT_FINAL]
    c.fetching = 1  # the first start's download
    assert c.speech_wait() == f"Downloading {final.name}…: dictation works once it is here"
    c.downloads[final.id] = 0.42
    assert c.speech_wait() == f"Downloading {final.name}… 42%: dictation works once it is here"
    models.path(final).parent.mkdir(parents=True)
    models.path(final).write_bytes(b"gguf")
    assert c.speech_wait() is None


def test_a_failed_download_is_tried_again_when_dictation_is_pressed(data, monkeypatch):
    choose(data)
    c = Controller()
    final = models.BY_ID[models.DEFAULT_FINAL]
    again = threading.Event()
    monkeypatch.setattr(c, "_fetch", again.set)
    c.download_error = "no connection"
    assert c.speech_wait() == f"{final.name} could not be downloaded (no connection): trying again"
    assert again.wait(5)


def test_fetches_run_one_at_a_time_and_gemma_waits_for_the_last(data, monkeypatch):
    choose(data)
    c = Controller()
    inside, release, order = threading.Event(), threading.Event(), []

    def ensure(spec, progress):
        order.append(spec.id)
        if len(order) == 1:
            inside.set()
            release.wait(5)

    monkeypatch.setattr(models, "ensure", ensure)
    monkeypatch.setattr(llm, "downloaded", lambda: False)
    monkeypatch.setattr(c, "_fetch_llm", lambda: order.append("gemma"))
    first = threading.Thread(target=c._fetch)
    first.start()
    assert inside.wait(5)
    second = threading.Thread(target=c._fetch)  # a new final model, chosen meanwhile
    second.start()
    second.join(0.2)
    assert c.fetching == 2 and order == [models.DEFAULT_FINAL]  # waits for the first
    release.set()
    first.join(5)
    second.join(5)
    assert order.count("gemma") == 1 and order[-1] == "gemma" and c.fetching == 0


def test_the_welcome_suggests_a_language_from_windows():
    assert languages.suggest_target(["ru-RU", "en-US"]) == "ru"
    assert languages.suggest_target(["en-US", "pl-PL"]) == "pl"  # English Windows, a Polish keyboard
    assert languages.suggest_target(["zh-CN"]) == "zh-Hans"
    assert languages.suggest_target(["en-GB"]) is None  # English calls need no translation
    assert languages.suggest_target(["ka-GE"]) is None  # not a target


def test_the_state_carries_what_the_welcome_needs(data, monkeypatch):
    monkeypatch.setattr(app.system, "preferred_languages", lambda: ["en-US", "uk-UA"])
    monkeypatch.setattr(app.system, "gpu", lambda: ("NVIDIA GeForce RTX 4070 Ti", 12 << 30))
    state = Controller().api_state()
    assert state["suggested_target"] == "uk" and state["legal"] is False
    assert state["gpu"] == {"name": "NVIDIA GeForce RTX 4070 Ti", "memory": 12 << 30}
    monkeypatch.setattr(app.system, "gpu", lambda: None)
    assert Controller().api_state()["gpu"] is None


def test_feedback_is_an_email_with_the_version_and_what_helps():
    url = app.feedback_url("0.2.0", ["Graphics: RTX 4070 Ti", "Language model: Gemma 4 E4B"])
    assert url.startswith("mailto:hello@appkin.dev?")
    query = urllib.parse.parse_qs(url.split("?", 1)[1])
    assert query["subject"] == ["Subtle 0.2.0"]
    assert query["body"][0].endswith("Graphics: RTX 4070 Ti\nLanguage model: Gemma 4 E4B")
    assert "+" not in url  # spaces as %20: mail apps read + as a plus
    assert app.feedback_url(None, []).split("subject=")[1].startswith("Subtle&")  # no version known yet


def test_feedback_says_where_subtle_runs_from(data, monkeypatch):
    monkeypatch.setattr(app.system, "gpu", lambda: None)
    body = urllib.parse.parse_qs(Controller().api_feedback()["url"].split("?", 1)[1])["body"][0]
    assert "Started from: source" in body and "Graphics: integrated or none" in body
    assert "Language model: no language model" in body


def test_source_opens_this_versions_tag_and_only_that(data, monkeypatch):
    opened = []
    monkeypatch.setattr(app.system, "open_path", opened.append)
    c = Controller()
    assert c.api_source()["url"] == "https://github.com/muspelheim/subtle"  # run.cmd: no version known
    c.update = {"current": "0.4.0"}
    assert c.api_source()["url"] == "https://github.com/muspelheim/subtle/tree/v0.4.0"
    assert opened == ["https://github.com/muspelheim/subtle", "https://github.com/muspelheim/subtle/tree/v0.4.0"]


def test_asked_once_flags_are_settings():
    assert {"welcome_done", "consent_reminded", "autostart_offered"} <= settings.DEFAULTS.keys()
