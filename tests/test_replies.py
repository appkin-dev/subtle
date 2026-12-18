"""Turn boundaries, language choices and recording review, without audio hardware or a model."""

import json
import threading
import time
from contextlib import nullcontext
from functools import partial
from pathlib import Path
from types import SimpleNamespace

import numpy as np
import pytest

from subtle import files, llm, models, notes, replies, store
from subtle.asr import SAMPLE_RATE
from subtle.audio import Mixer
from subtle.controller import Controller
from subtle.pipeline import LiveSession
from subtle.record import Recorder
from subtle.settings import Settings

from fakes import choose

QUESTION = "Could you review the report by Friday?"
TRANSLATION = "Можете проверить отчёт к пятнице?"
SUMMARY = "Нужно согласовать срок проверки отчёта."


def request(line=1):
    return {"line": line, "translation": TRANSLATION,
            "first": {"text": "Let me check the scope first.", "translation": "Дайте сначала уточнить объём."},
            "second": {"text": "Would Monday work?", "translation": "Подойдёт понедельник?"}}


def answer(*items):
    return json.dumps({"summary": SUMMARY, "requests": items}, ensure_ascii=False)


@pytest.fixture
def app(tmp_path, monkeypatch):
    monkeypatch.setattr(models, "data_dir", lambda: tmp_path)
    monkeypatch.setattr(llm, "running", lambda: True)
    choose(tmp_path, target_language="ru", unload_after_min=0)
    c = Controller()
    c.events = []
    c.listeners.append(c.events.append)
    return c


def start(c):
    c.session = SimpleNamespace(target="ru", recorder=SimpleNamespace(id="call", folder="here"), stop=lambda: None)


def wait(c):
    for name in ("file_job", "reply_job", "notes_job"):
        if job := getattr(c, name):  # finishing the file may start the notes worker
            job.join(4)
            assert not job.is_alive()


def test_live_uses_only_recent_context_and_validates_both_drafts(monkeypatch):
    def complete(system, user, **kwargs):
        assert "Russian" in system and "English" in system
        assert kwargs["schema"] is replies.SCHEMA
        assert "old sentence" not in user and json.loads(user)["lines"][-1]["text"] == QUESTION
        return answer(request(replies.CONTEXT))

    monkeypatch.setattr(llm, "complete", complete)
    lines = [{"text": "old sentence", "at": 0, "speaker": 1}]
    lines.extend({"text": QUESTION, "at": i, "speaker": 2} for i in range(replies.CONTEXT))
    got = replies.live(lines, "ru", "en")
    assert got["summary"] == SUMMARY
    [q] = got["requests"]
    assert q["source"] == QUESTION and q["translation"] == TRANSLATION and q["at"] == replies.CONTEXT - 1
    assert q["options"] == [request()["first"], request()["second"]]


@pytest.mark.parametrize("item", [None, request(True), request(7), request(1),
                                  dict(request(2), second=request()["first"]), dict(request(2), first={})])
def test_unsubstantiated_or_incomplete_advice_is_not_shown(monkeypatch, item):
    monkeypatch.setattr(llm, "complete", lambda *a, **k: answer(item) if item else answer())
    lines = [{"text": "My question?", "at": 0, "speaker": "me"}, {"text": QUESTION, "at": 1, "speaker": 2}]
    result = replies.live(lines, "ru", "en")
    assert result["requests"] == [] and result["summary"] == SUMMARY


def test_off_and_no_model_make_no_requests_and_settings_persist(app, monkeypatch):
    start(app)
    app.api_settings({"live_summary": False})
    called = []
    monkeypatch.setattr(llm, "complete", lambda *a, **k: called.append(a))
    app._on_session_event("call", "sentence", 1, QUESTION, "en-US")
    assert app.reply_job is None
    app.api_settings({"reply_enabled": True, "llm_provider": "none", "reply_language": "fr",
                      "reply_translation": "uk", "file_target": "de"})
    app._on_session_event("call", "sentence", 2, QUESTION, "en-US")
    assert app.reply_job is None and not called
    saved = Settings()
    assert [saved[k] for k in ("reply_enabled", "reply_language", "reply_translation", "file_target",
                               "target_language")] == [True, "fr", "uk", "de", "ru"]
    for change in ({"live_summary": "yes"}, {"reply_enabled": "no"}, {"file_target": "zz"}, {"reply_language": None}):
        with pytest.raises(ValueError):
            app.api_settings(change)


def test_both_speakers_trigger_drafts_but_no_partials_or_previous_calls_leak(app, monkeypatch):
    calls = []

    def complete(system, user, **kwargs):
        calls.append(json.loads(user)["lines"])
        assert "French" in system and "Ukrainian" in system
        return answer(request(len(calls[-1])))

    monkeypatch.setattr(llm, "complete", complete)
    monkeypatch.setattr(replies, "PAUSE", 0.1)
    start(app)
    app.api_settings({"reply_enabled": True, "reply_translation": "uk", "reply_language": "fr"})
    event = app._on_session_event
    event("previous", "sentence", 1, "secret from yesterday", "en-US")
    event("call", "partial", 2, "rough words")
    event("call", "sentence", 2, "Hello.", "en-US")
    event("call", "speaker", 2, "me")
    wait(app)
    assert calls == [[{"line": 1, "speaker": "Me", "text": "Hello."}]]
    assert app.reply["follow_up"] and len(app.reply["requests"][0]["options"]) == 2
    event("call", "sentence", 3, "The report is ready.", "en-US")
    event("call", "sentence", 4, QUESTION, "en-US")
    wait(app)
    assert [s["text"] for s in calls[-1]] == ["Hello.", "The report is ready.", QUESTION]
    assert app.reply["requests"][0]["source"] == QUESTION
    event("call", "sentence", 5, "I can check.", "en-US")
    assert app.reply["summary"] == SUMMARY and not app.reply["requests"]
    event("call", "speaker", 5, "me")
    wait(app)
    assert app.reply["follow_up"] and len(calls) == 3
    assert app.reply["requests"][0]["source"] == "I can check."


def test_translation_and_both_replies_arrive_while_the_call_is_still_running(app, tmp_path, monkeypatch):
    """Two tracks and actual session events. Only recognition and model answers are simulated."""
    app.api_settings({"reply_enabled": True})
    monkeypatch.setattr(replies, "PAUSE", 0.05)
    calls = []

    def complete(system, user, **kwargs):
        if kwargs.get("schema") in (replies.SCHEMA, replies.FOLLOW_UP):
            calls.append(user)
            return answer(request(len(json.loads(user)["lines"])))
        return TRANSLATION

    monkeypatch.setattr(llm, "complete", complete)
    recorder = Recorder(tmp_path / "sessions" / "2026-12-01_10-00-00", ["Subtle meeting x"])
    session = LiveSession(SimpleNamespace(diar=None, final=None), lambda feed: Mixer(lambda f: None, lambda f: None, feed),
                          "en-US", "ru", partial(app._on_session_event, recorder.id), recorder)
    app.session, app.session_started = session, time.time()
    app.translating = session.translate()
    translated = threading.Event()
    app.listeners.append(lambda e: translated.set() if e["type"] == "translation" else None)
    voice = np.full(SAMPLE_RATE, 0.1, np.float32)
    silence = np.zeros_like(voice)
    try:
        session._tracks(voice, silence)
        session._sentence(QUESTION, "en-US", 0, SAMPLE_RATE)
        assert translated.wait(2)
        wait(app)
        assert app.status()["recording"] and app.notes_job is None
        assert app.lines[-1]["translation"] == TRANSLATION
        [live] = [e["result"] for e in app.events if e["type"] == "reply"]
        assert live["summary"] == SUMMARY and len(live["requests"][0]["options"]) == 2
        session._tracks(silence, voice)
        session._sentence("Let me check.", "en-US", SAMPLE_RATE, 2 * SAMPLE_RATE)
        wait(app)
        assert app.lines[-1]["speaker"] == "me"
        assert app.status()["recording"] and app.reply["follow_up"] and len(calls) == 2
        assert len(app.reply["requests"][0]["options"]) == 2
        assert json.loads(calls[-1])["previous_summary"] == SUMMARY
    finally:
        session.translator.close()
        session.translator.thread.join(2)
        recorder.close()


@pytest.mark.parametrize("interrupt", ["stop", "disable", "new", "mic", "clear"])
def test_a_slow_reply_cannot_overwrite_a_new_turn(app, monkeypatch, interrupt):
    started, release = threading.Event(), threading.Event()
    calls = []

    def slow(system, user, **kwargs):
        calls.append(user)
        started.set()
        release.wait(3)
        return answer(request(len(json.loads(user)["lines"])))

    start(app)
    app.api_settings({"reply_enabled": True})
    monkeypatch.setattr(llm, "complete", slow)
    monkeypatch.setattr(replies, "PAUSE", 0.04)
    app._on_session_event("call", "sentence", 1, QUESTION, "en-US")
    assert started.wait(2)
    if interrupt == "stop":
        app.api_stop()
    elif interrupt == "disable":
        app.api_settings({"reply_enabled": False, "live_summary": False})
    elif interrupt == "clear":
        app.api_clear()
    else:
        app._on_session_event("call", "sentence", 2, "What about June?", "en-US")
        if interrupt == "mic":
            app._on_session_event("call", "speaker", 2, "me")
    release.set()
    wait(app)
    results = [e["result"] for e in app.events if e["type"] == "reply"]
    if interrupt in ("new", "mic"):
        assert len(results) == 2 and results[0]["summary"] == SUMMARY and not results[0]["requests"]
        assert results[-1]["requests"][0]["source"] == "What about June?"
        assert results[-1]["follow_up"] == (interrupt == "mic")
    else:
        assert results == [] and app.reply is None and len(calls) == 1


def test_live_error_is_recoverable(app, monkeypatch):
    start(app)
    app.api_settings({"reply_enabled": True})
    monkeypatch.setattr(replies, "PAUSE", 0)
    answers = iter(["bad JSON", answer()])
    monkeypatch.setattr(llm, "complete", lambda *a, **k: next(answers))
    app._on_session_event("call", "sentence", 1, QUESTION, "en-US")
    wait(app)
    assert "error" in app.reply
    app._on_session_event("call", "sentence", 2, "It's all sorted.", "en-US")
    wait(app)
    assert app.reply["summary"] == SUMMARY and not app.reply["requests"]


def test_live_summary_alone_tracks_decisions_and_survives_model_errors(app, monkeypatch):
    start(app)
    assert app.settings["live_summary"] and not app.settings["reply_enabled"]
    monkeypatch.setattr(replies, "PAUSE", 0)
    calls = []

    def complete(system, user, schema, **kwargs):
        assert schema is replies.SUMMARY and "Russian" in system
        calls.append(json.loads(user))
        if len(calls) == 2:
            raise RuntimeError("offline")
        return json.dumps({"summary": SUMMARY})

    monkeypatch.setattr(llm, "complete", complete)
    for n in range(3):
        app._on_session_event("call", "sentence", n, "The report is ready.", "en-US")
        wait(app)
        assert app.reply["summary"] == SUMMARY and not app.reply["requests"]
        assert ("error" in app.reply) == (n == 1)
    assert calls[-1]["previous_summary"] == SUMMARY
    app.api_clear()
    app._on_session_event("call", "sentence", 4, "A new topic.", "en-US")
    wait(app)
    assert "previous_summary" not in calls[-1]


def test_external_providers_need_explicit_opt_in_for_extra_live_requests(tmp_path, monkeypatch):
    monkeypatch.setattr(models, "data_dir", lambda: tmp_path)
    settings = Settings()
    settings.update({"llm_provider": "openai", "welcome_done": True})
    assert not settings.snapshot()["live_summary"]
    settings.update({"live_summary": True})
    assert Settings()["live_summary"]


def test_disable_summary_keeps_follow_ups_available(app, monkeypatch):
    start(app)
    app.api_settings({"live_summary": False, "reply_enabled": True})
    monkeypatch.setattr(replies, "PAUSE", 0.02)
    monkeypatch.setattr(llm, "complete", lambda *a, **k: answer(request()))
    app._on_session_event("call", "sentence", 1, "Let me check.", "en-US")
    app._on_session_event("call", "speaker", 1, "me")
    wait(app)
    assert not app.reply["summary"] and app.reply["follow_up"] and app.reply["requests"]


def test_long_turns_do_not_starve_the_summary(app, monkeypatch):
    start(app)
    monkeypatch.setattr(replies, "PAUSE", 30)
    monkeypatch.setattr(replies, "MAX_WAIT", 0.12)
    monkeypatch.setattr(llm, "complete", lambda *a, **kw: answer())
    app._on_session_event("call", "sentence", 1, "First.", "en-US")
    first = app.reply_turn[1]
    app._on_session_event("call", "sentence", 2, "Second.", "en-US")
    assert app.reply_turn[1] == first
    wait(app)
    assert app.reply["summary"] == SUMMARY


def test_model_start_failure_does_not_restart_the_download_for_each_sentence(app, monkeypatch):
    start(app)
    app.session.translator = None
    app.api_settings({"reply_enabled": True})
    attempts = []

    def offline(progress):
        attempts.append(1)
        raise RuntimeError("offline")

    monkeypatch.setattr(replies, "PAUSE", 0)
    monkeypatch.setattr(llm, "running", lambda: False)
    monkeypatch.setattr(llm, "start", offline)
    for sid in (1, 2):
        app._on_session_event("call", "sentence", sid, QUESTION, "en-US")
        wait(app)
        assert "offline" in app.reply["error"]
    assert len(attempts) == 1


@pytest.mark.parametrize("override,expected", [(None, "ru"), ("fr", "fr")])
def test_recording_with_translation_off_uses_reply_language_settings(app, tmp_path, monkeypatch, override, expected):
    app.api_settings({"target_language": "de", "reply_enabled": True, "reply_translation": override,
                      "reply_language": expected})
    store.create_session("s", "file", "2026-12-01T10:00:00", "Translate to: off · File", str(tmp_path))
    store.add_sentence("s", 1, 0, 3, QUESTION, "en-US", 1)
    store.finish_session("s", 3)

    def complete(system, user, schema, **kwargs):
        if schema is notes.SCHEMA:
            return json.dumps({"summary": SUMMARY, "questions": [{"line": 1, "text": TRANSLATION}]})
        return answer(request())

    monkeypatch.setattr(llm, "complete", complete)
    app._auto_notes("s")
    wait(app)
    made = app.api_session("s")["notes"]
    assert made["lang"] == made["replies"]["read"] == expected
    [item] = made["replies"]["requests"]
    assert len(item["options"]) == 2 and all(not o["translation"] for o in item["options"])


@pytest.mark.parametrize("target,expected", [("meeting", "ru"), ("fr", "fr"), (None, None)])
def test_file_translation_starts_a_cold_model_and_keeps_the_meeting_language(app, tmp_path, monkeypatch, target, expected):
    app.api_settings({"file_target": target})
    ready = []
    monkeypatch.setattr(llm, "running", lambda: bool(ready))
    monkeypatch.setattr(llm, "start", lambda progress: ready.append(True))
    translated = {"ru": TRANSLATION, "fr": "Pourriez-vous relire le rapport avant vendredi ?"}

    def complete(system, user, **kwargs):
        assert ready and ("Russian" if expected == "ru" else "French") in user
        return translated[expected]

    monkeypatch.setattr(llm, "complete", complete)
    monkeypatch.setattr(files, "decode", lambda path, progress: np.full(SAMPLE_RATE, 0.1, np.float32))
    monkeypatch.setattr(files, "stretches", lambda vad, pcm: [(0, len(pcm))])
    monkeypatch.setattr(files, "_diarize", lambda *a: None)
    monkeypatch.setattr(files, "transcribe", lambda *a: [
        SimpleNamespace(text=QUESTION, lang="en-US", start=0, end=SAMPLE_RATE)])
    app.models_for_use = lambda: SimpleNamespace(vad=None, final=SimpleNamespace(session=nullcontext), final_id="fake")
    audio = tmp_path / "call.wav"
    audio.touch()
    app.api_transcribe_file(str(audio))
    wait(app)
    assert app.settings["target_language"] == "ru"
    assert bool(ready) == bool(expected)
    [session] = app.api_sessions()
    [line] = app.api_session(session["name"])["lines"]
    assert line["translation"] == translated.get(expected)
    export = (Path(session["path"]) / "transcript.md").read_text(encoding="utf-8")
    assert QUESTION in export and (not expected or translated[expected] in export)


@pytest.mark.parametrize("failed", [False, True])
def test_review_even_a_short_recording_and_keep_notes_if_drafts_fail(app, tmp_path, monkeypatch, failed):
    app.api_settings({"reply_enabled": True})
    folder = tmp_path / "session"
    folder.mkdir()
    store.create_session("s", "file", "2026-12-01T10:00:00", "Translate to: de · File", str(folder))
    store.add_sentence("s", 1, 0, 3, "What about me?", "en-US", "me")
    store.add_sentence("s", 2, 4, 8, QUESTION, "en-US", 1)
    store.finish_session("s", 8)

    def complete(system, user, schema, **kwargs):
        assert "German" in system
        if schema is notes.SCHEMA:
            return json.dumps({"summary": "Der Bericht ist fertig.", "questions": [
                {"text": "Und ich?", "line": 1}, {"text": "Bis Freitag?", "line": 2}]})
        assert "What about me?" not in user and QUESTION in user
        if failed:
            raise RuntimeError("offline")
        return answer(request())

    monkeypatch.setattr(llm, "complete", complete)
    app._auto_notes("s")
    wait(app)
    made = app.api_session("s")["notes"]
    assert made["summary"] == "Der Bericht ist fertig." and made["lang"] == "de"
    if failed:
        assert "replies" not in made and any("offline" in e.get("message", "") for e in app.events)
    else:
        assert made["replies"]["requests"][0]["at"] == 4
        assert "Would Monday" not in (folder / "notes.md").read_text(encoding="utf-8")
