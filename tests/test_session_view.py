import json
import time
from types import SimpleNamespace

import pytest

from subtle import controller, mcp, models, store
from subtle.controller import Controller

from fakes import choose


@pytest.fixture(autouse=True)
def data(tmp_path, monkeypatch):
    monkeypatch.setattr(models, "data_dir", lambda: tmp_path)
    return tmp_path


def test_session_lines_are_what_the_feed_draws():
    store.create_session("2026-12-01_10-00-00", "meeting", "2026-12-01T10:00:00", "Subtle meeting", "/s/a")
    store.add_sentence("2026-12-01_10-00-00", 7, 1.5, 4.0, "Привет", "ru-RU", "me", "Hi")
    store.add_sentence("2026-12-01_10-00-00", 8, 5.0, 9.5, "Fine", "en-US", 3)
    store.add_sentence("2026-12-01_10-00-00", 9, 10.0, 12.0, "Hm")
    store.set_notes("2026-12-01_10-00-00", {"version": 1, "summary": "Ok"})
    c = Controller()

    s = c.call("session", {"session": "2026-12-01_10-00-00"})
    assert s["lines"] == [
        {"id": 7, "at": 1.5, "lang": "ru-RU", "text": "Привет", "translation": "Hi", "speaker": "me"},
        {"id": 8, "at": 5.0, "lang": "en-US", "text": "Fine", "translation": None, "speaker": 3},
        {"id": 9, "at": 10.0, "lang": None, "text": "Hm", "translation": None, "speaker": None}]
    assert s["duration_s"] == 12.0  # unfinished: up to the last sentence
    assert s["notes"] == {"version": 1, "summary": "Ok"} and s["hidden"] is False and s["folder"] == "/s/a"
    store.finish_session("2026-12-01_10-00-00", 61.0)
    assert c.api_session("2026-12-01_10-00-00")["duration_s"] == 61.0
    with pytest.raises(LookupError):
        c.api_session("gone")


def test_hide_from_claude():
    store.create_session("a", "meeting", "2026-12-01T10:00:00", "Subtle meeting", "/s/a")
    c = Controller()
    events = []
    c.listeners.append(events.append)
    assert c.api_set_hidden("a", True) == {"hidden": True}
    assert store.get_session("a")["hidden"] is True
    assert events[-1]["type"] == "sessions" and events[-1]["sessions"][0]["hidden"] is True
    assert c.api_set_hidden("a", False) == {"hidden": False} and not c.api_sessions()[0]["hidden"]


def test_claude_settings(data):
    c = Controller()
    assert c.settings["claude_access"] is False  # opt-in
    c.api_settings({"claude_access": True})
    assert json.loads((data / "settings.json").read_text(encoding="utf-8"))["claude_access"] is True

    setup = c.api_state()["claude"]
    assert setup["desktop"] == str(mcp.desktop_config())
    assert setup["code"][0][1].startswith("claude mcp add subtle --scope user")
    result = c.api_add_to_claude_desktop()
    assert result["changed"] and "subtle" in json.loads(open(setup["desktop"], encoding="utf-8").read())["mcpServers"]


def test_a_dead_language_model_shows_in_the_status(monkeypatch, data):
    from subtle import llm

    choose(data)
    c = Controller()
    c.translator = "ready"
    monkeypatch.setattr(llm, "running", lambda: True)
    assert c.status()["translator"] == "ready"
    monkeypatch.setattr(llm, "running", lambda: False)  # llama-server crashed mid-meeting
    assert c.status()["translator"].startswith("error:")


def test_a_translator_on_the_cpu_says_why_in_the_status(monkeypatch):
    from subtle import llm

    c = Controller()
    monkeypatch.setattr(llm, "on_cpu", lambda: None)
    assert c.status()["translator_cpu"] is None
    monkeypatch.setattr(llm, "on_cpu", lambda: "ggml_vulkan: out of memory")  # fell back from the GPU
    assert c.status()["translator_cpu"] == "the GPU could not load it"
    monkeypatch.setattr(llm, "on_cpu", lambda: llm.INTEGRATED)  # there from the start
    assert c.status()["translator_cpu"] == llm.INTEGRATED


def test_a_failed_language_model_is_not_restarted_by_every_dictation(monkeypatch, data):
    from subtle import llm
    starts = []
    monkeypatch.setattr(llm, "downloaded", lambda: True)
    monkeypatch.setattr(Controller, "_prepare_translator", lambda self: starts.append(1))
    choose(data)
    c = Controller()
    c.translator = "idle"  # unloaded: start it
    c.prepare_llm()
    c.translator = "llama-server exited (1): out of memory"  # failed: Retry in Settings
    c.prepare_llm()
    assert starts == [1]


def test_dictations_come_with_the_state_and_clear(data):
    store.add_dictation("2026-12-03T15:00:00.000", "en-US", "so um I go", "so I go", "So I went.", "polish", None,
                        "a.wav", {"recognize": 0.03, "polish": 0.4, "asr_device": "gpu", "total": 0.5})
    (data / "dictations").mkdir()
    (data / "dictations" / "a.wav").write_bytes(b"RIFF")
    c = Controller()
    [d] = c.api_state()["dictations"]
    assert d["typed"] == "So I went." and d["summary"] == "recognize 0.03 s · polish 0.40 s"
    assert c.call("clear_dictations", {}) == [] and c.api_dictations() == []
    assert not (data / "dictations").exists()


def test_the_shells_updater_shows_in_settings_and_check_now_reaches_it():
    c = Controller()
    events = []
    c.listeners.append(events.append)
    assert c.api_state()["update"] is None  # run.cmd or a browser: no shell, no updates
    with pytest.raises(RuntimeError, match="installed app"):
        c.api_check_updates()
    asked = []
    c.check_updates = lambda: asked.append(True)
    c.call("check_updates", {})
    c.set_update({"state": "downloading", "current": "0.1.0", "version": "0.2.0", "progress": 40})
    assert asked and events[-1] == {"type": "update", "state": "downloading", "current": "0.1.0",
                                    "version": "0.2.0", "progress": 40}
    assert c.api_state()["update"]["version"] == "0.2.0"


def test_quitting_waits_for_a_meeting_that_is_saving(monkeypatch):
    """Stop, then Quit at once: the stop runs on another thread and must finish
    before the app ends (the session is already off the controller by then)."""
    import threading
    import time
    from types import SimpleNamespace

    from subtle import llm

    c = Controller()
    monkeypatch.setattr(llm, "stop", lambda: None)
    saving, saved = threading.Event(), []

    def stop():
        saving.set()
        time.sleep(0.3)
        saved.append(True)

    monkeypatch.setattr(c, "_auto_notes", lambda session_id: None)
    c.session = SimpleNamespace(stop=stop, recorder=SimpleNamespace(id="x", folder="/nowhere"))
    threading.Thread(target=c.api_stop, daemon=True).start()
    assert saving.wait(5)
    c.shutdown()
    assert saved == [True]


def test_an_update_waits_for_downloads():
    c = Controller()
    assert c.busy() is False
    c.downloads["parakeet-ultra"] = 0.4
    assert c.busy() is True


def test_no_meeting_starts_once_quitting_began(monkeypatch):
    """Quit from the shell while a Start is on its way (its thread not yet in api_start)."""
    from subtle import llm

    c = Controller()
    monkeypatch.setattr(llm, "stop", lambda: None)
    c.shutdown()
    with pytest.raises(RuntimeError, match="quitting"):
        c.api_start()
    assert c.session is None


@pytest.fixture
def call(monkeypatch):
    """A controller in a meeting; `call.quiet(s)` says how long the others have been silent."""
    c = Controller()
    session = SimpleNamespace(asr=SimpleNamespace(language="pl-PL"), last=time.monotonic(),
                              others_last=lambda: session.last)
    session.others_here = lambda: setattr(session, "last", time.monotonic())
    c.session = session
    events, stopped = [], []
    c.listeners.append(events.append)
    monkeypatch.setattr(c, "api_stop", lambda: stopped.append(True))

    def quiet(seconds):
        session.last = time.monotonic() - seconds
        c._check_call(session)

    return SimpleNamespace(c=c, session=session, stopped=stopped, quiet=quiet,
                           asked=lambda: [e["stopped"] for e in events if e["type"] == "call_over"])


def test_a_call_fallen_silent_is_asked_about_then_stopped(call):
    call.quiet(controller.QUIET_S - 5)
    assert call.c.status()["stops_at"] is None and not call.asked()
    call.quiet(controller.QUIET_S + 1)
    stops_at = call.c.status()["stops_at"]
    assert 0 < stops_at - time.time() <= controller.ANSWER_S and call.asked() == [False]
    call.quiet(controller.QUIET_S + 10)
    assert call.c.stops_at == stops_at and call.asked() == [False] and not call.stopped
    call.c.ask_at = time.time() - 1
    call.quiet(controller.QUIET_S + 60)
    assert call.asked() == [False, False]  # again: the pill may have gone unseen
    call.c.stops_at = time.time() - 1
    call.quiet(controller.QUIET_S + controller.ANSWER_S)
    assert call.stopped == [True] and call.asked() == [False, False, True]


def test_a_call_that_goes_on_is_not_stopped(call):
    call.quiet(controller.QUIET_S + 1)
    call.quiet(1)  # they spoke
    assert call.c.stops_at is None
    call.quiet(controller.QUIET_S + 1)
    call.c.call("keep_recording", {})  # or the user says so
    call.c._check_call(call.session)
    assert call.c.stops_at is None and not call.stopped


def test_a_call_already_stopped_is_left_alone(call):
    call.c.session = None
    call.quiet(controller.QUIET_S + 1)
    assert call.c.stops_at is None and not call.asked() and not call.stopped


def test_a_recording_of_you_alone_is_never_stopped(call):
    call.session.last = None
    call.session.others_last = lambda: None
    call.c._check_call(call.session)
    assert call.c.stops_at is None and not call.asked()


def test_the_speech_language_changes_during_a_meeting(call):
    call.c.api_settings({"speech_language": "en-GB"})
    assert call.session.asr.language == "en-GB"
    call.c.session = None
    call.c.api_settings({"speech_language": None})
