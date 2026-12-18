import re
from functools import partial
from types import SimpleNamespace

import numpy as np
import pytest

from subtle import controller, dictation, llm, models, rules, store, translate
from subtle.dictation import Dictation

from fakes import FakeModels
from subtle.pipeline import LiveSession
from subtle.record import Recorder

CLAUDE = [{"from": "cloud code", "to": "Claude Code"}, {"from": "MP server", "to": "MCP server"}]


@pytest.fixture(autouse=True)
def data(tmp_path, monkeypatch):
    monkeypatch.setattr(models, "data_dir", lambda: tmp_path)
    return tmp_path


# ---- applying rules -----------------------------------------------------------

def test_phrases_are_fixed_in_any_case_and_spacing():
    assert rules.apply("We use cloud code daily.", CLAUDE) == "We use Claude Code daily."
    assert rules.apply("CLOUD  CODE and Cloud\ncode", CLAUDE) == "Claude Code and Claude Code"
    assert rules.apply("Start the mp server (MP server).", CLAUDE) == "Start the MCP server (MCP server)."


def test_only_whole_words():
    text = "cloudy code, cloud codes, AMP server, MP servers, MP3 server, the cloud is cold"
    assert rules.apply(text, CLAUDE) == text


def test_cyrillic():
    fixes = [{"from": "эмпи сервер", "to": "MCP сервер"}, {"from": "клод", "to": "Claude"}]
    assert rules.apply("Запусти Эмпи Сервер, спроси клод.", fixes) == "Запусти MCP сервер, спроси Claude."
    assert rules.apply("эмписервер, клодик, ЭМПИ сервера", fixes) == "эмписервер, клодик, ЭМПИ сервера"


def test_the_longest_phrase_wins_and_nothing_is_replaced_twice():
    fixes = [{"from": "code", "to": "Code"}, {"from": "cloud code", "to": "Claude Code"},
             {"from": "Claude", "to": "WRONG"}]
    assert rules.apply("cloud code and code", fixes) == "Claude Code and Code"


def test_the_replacement_is_taken_literally():
    assert rules.apply("see plus plus", [{"from": "see plus plus", "to": r"C++ \1 \g<0>"}]) == r"C++ \1 \g<0>"
    assert rules.apply("c++ code", [{"from": "c++", "to": "C++"}]) == "C++ code"


def test_no_rules_change_nothing():
    assert rules.apply("cloud code", []) == "cloud code"
    assert rules.apply("cloud code", [{"from": "  ", "to": "x"}]) == "cloud code"


def test_adding_replaces_a_rule_for_the_same_phrase():
    assert rules.add(CLAUDE, " Cloud  Code", "Claude Code!") == [CLAUDE[1], {"from": "Cloud Code", "to": "Claude Code!"}]
    with pytest.raises(ValueError):
        rules.add([], "cloud", " ")
    with pytest.raises(ValueError):
        rules.add([], "Claude", "Claude")


# ---- proposing a rule from a correction -----------------------------------------

@pytest.mark.parametrize("old, new, rule", [
    ("we use cloud code daily", "we use Claude Code daily", ("cloud code", "Claude Code")),
    ("so cloud code, right", "so Claude Code, right", ("cloud code", "Claude Code")),
    ("Let's start the MP server.", "Let's start the MCP server.", ("MP server", "MCP server")),  # + the next word
    ("I asked cloud.", "I asked Claude.", ("asked cloud", "asked Claude")),  # at the end: + the one before
    ("mcp server is up", "MCP server is up", ("mcp server", "MCP server")),
    ("запусти эмпи сервер", "запусти MCP сервер", ("эмпи сервер", "MCP сервер")),
])
def test_proposals(old, new, rule):
    assert rules.propose(old, new) == {"from": rule[0], "to": rule[1]}


@pytest.mark.parametrize("old, new", [
    ("same text", "same text"),
    ("Cloud.", "Claude."),                 # a lone word: no blanket rule
    ("Yes, cloud.", "Yes, Claude."),       # its only neighbour is across a comma
    ("so so we go", "so we go"),           # a deletion
    ("use code", "use Claude code"),       # an insertion
    ("hello world", "hello, world."),      # punctuation
    ("one two three four five six", "uno dos tres cuatro cinco seis"),  # a rewrite
])
def test_no_proposal(old, new):
    assert rules.propose(old, new) is None


# ---- correcting a saved line ------------------------------------------------------

def recorded(data, lines, translate_to="Russian", lang="en-US"):
    """A finished meeting with `lines` of (text, translation) said in `lang`."""
    rec = Recorder(data / "sessions" / "2026-12-02_10-00-00", [
        "Subtle meeting 2026-12-02 10:00:00", f"Speech: auto · Translate to: {translate_to} · Final pass: Parakeet"])
    for sid, (text, translation) in enumerate(lines, 1):
        rec.sentence(sid, text, lang, sid * 16000, (sid + 1) * 16000)
        rec.event("translation", sid, translation)
    rec.close()
    return rec


@pytest.fixture
def app(monkeypatch):
    asked = []

    def fake(text, lang, target, terms=()):
        asked.append((text, lang, target))
        return "Откроем Claude Code."

    monkeypatch.setattr(translate, "translate", fake)
    monkeypatch.setattr(llm, "running", lambda: True)
    c = controller.Controller()
    c.asked, c.events = asked, []
    c.listeners.append(c.events.append)
    return c


def test_a_correction_is_saved_searchable_translated_and_suggests_a_rule(app, data):
    rec = recorded(data, [("Let's open cloud code.", "Откроем облачный код."), ("Hello.", None)])
    got = app.api_edit_sentence(rec.id, 1, " Let's open  Claude Code. ")
    assert got == {"text": "Let's open Claude Code.", "translation": "Откроем Claude Code.",
                   "rule": {"from": "cloud code", "to": "Claude Code"}, "error": None}
    assert app.asked == [("Let's open Claude Code.", "en-US", "ru")]
    s = store.get_session(rec.id)
    assert [(x["text"], x["translation"]) for x in s["sentences"]] == [
        ("Let's open Claude Code.", "Откроем Claude Code."), ("Hello.", None)]
    assert [h["sid"] for h in store.search("claude")] == [1] and store.search("cloud") == []
    assert "Let's open Claude Code.  \n→ Откроем Claude Code." in (rec.folder / "transcript.md").read_text("utf-8")
    assert {"type": "edited", "session": rec.id, "id": 1, "text": "Let's open Claude Code.",
            "translation": "Откроем Claude Code."} in app.events


def test_a_known_rule_is_not_proposed_and_an_untranslated_line_stays_so(app, data):
    rec = recorded(data, [("Start the MP server.", None)], translate_to="off")
    app.api_add_rule({"from": "mp server", "to": "MCP server"})
    app.lines = [{"id": 1, "session": "another", "text": "Start"},
                 {"id": 1, "session": rec.id, "text": "Start the MP server.", "translation": None}]
    got = app.api_edit_sentence(rec.id, 1, "Start the MCP server.")
    assert got["rule"] is None and got["translation"] is None and app.asked == []
    assert [ln["text"] for ln in app.lines] == ["Start", "Start the MCP server."]


def test_a_failed_translation_drops_the_old_one_and_saving_again_retries(app, data, monkeypatch):
    rec = recorded(data, [("cloud code rocks", "облачный код рулит")])

    def down(*a, **named):
        raise llm.Unavailable("The language model is not running")

    monkeypatch.setattr(translate, "translate", down)
    got = app.api_edit_sentence(rec.id, 1, "Claude Code rocks")
    assert got["translation"] is None  # the old one is of the old text
    assert got["error"] == ("Not translated: The language model is not running. "
                            "To try again, click the line and press Enter")
    assert [(x["text"], x["translation"]) for x in store.get_session(rec.id)["sentences"]] == [
        ("Claude Code rocks", None)]
    assert "→" not in (rec.folder / "transcript.md").read_text("utf-8")
    assert app.events[-1] == {"type": "edited", "session": rec.id, "id": 1, "text": "Claude Code rocks",
                              "translation": None}

    monkeypatch.setattr(translate, "translate", lambda text, lang, target, terms=(): "Клод Код рулит")
    got = app.api_edit_sentence(rec.id, 1, "Claude Code rocks")  # saved again as it is
    assert got == {"text": "Claude Code rocks", "translation": "Клод Код рулит", "rule": None, "error": None}
    assert store.get_session(rec.id)["sentences"][0]["translation"] == "Клод Код рулит"
    assert "Claude Code rocks  \n→ Клод Код рулит" in (rec.folder / "transcript.md").read_text("utf-8")
    assert app.events[-1]["translation"] == "Клод Код рулит"


@pytest.mark.parametrize("translate_to, lang", [("off", "en-US"), ("Russian", "ru-RU")])
def test_a_line_with_nothing_to_translate_is_not_sent_to_the_model(app, data, translate_to, lang):
    rec = recorded(data, [("Hello.", None)], translate_to, lang)
    assert app.api_edit_sentence(rec.id, 1, "Hello.")["translation"] is None
    assert app.api_edit_sentence(rec.id, 1, "Hello there.")["translation"] is None
    assert app.asked == []


def test_a_line_corrected_before_its_translation_came_keeps_the_new_one(app, data):
    """The Session view of a running meeting shows a line the translator still has as
    untranslated, so it can be corrected: the correction is translated, and the
    translator's late result for the old text is neither saved nor shown."""
    rec = Recorder(data / "sessions" / "2026-12-02_11-00-00", [
        "Subtle meeting 2026-12-02 11:00:00", "Speech: auto · Translate to: Russian · Final pass: Parakeet"])
    app.translating = True
    s = LiveSession(SimpleNamespace(diar=None, final=None), FakeSource, "en-US", None,
                    partial(app._on_session_event, rec.id), rec)
    s._sentence("Let's open cloud code.", "en-US", 0, 16000)
    [line] = app.lines
    assert line["translation"] == "" and store.get_session(rec.id)["sentences"][0]["translation"] is None

    got = app.api_edit_sentence(rec.id, line["id"], "Let's open Claude Code.")
    assert got["translation"] == "Откроем Claude Code." and app.asked == [("Let's open Claude Code.", "en-US", "ru")]
    s.on_event("translation", line["id"], "Откроем облачный код.", None)  # the translator, late
    s.on_event("translation", line["id"], None, "The language model stopped")
    rec.close()
    assert [(x["text"], x["translation"]) for x in store.get_session(rec.id)["sentences"]] == [
        ("Let's open Claude Code.", "Откроем Claude Code.")]
    assert line["translation"] == "Откроем Claude Code."
    assert [e for e in app.events if e["type"] == "translation"] == []


def test_nothing_to_correct(app, data):
    rec = recorded(data, [("Hello.", None)])
    with pytest.raises(ValueError):
        app.api_edit_sentence(rec.id, 1, "  ")
    with pytest.raises(LookupError):
        app.api_edit_sentence(rec.id, 9, "Hi.")
    with pytest.raises(LookupError):
        app.api_edit_sentence("gone", 1, "Hi.")


@pytest.mark.parametrize("about, code", [
    ("Speech: auto · Translate to: Russian · Final pass: Parakeet", "ru"),  # meetings name the language
    ("Speech: auto · Translate to: Chinese · Final pass: Parakeet", "zh-Hans"),
    ("Speech: None · Translate to: zh-Hans · Final pass: parakeet-ultra", "zh-Hans"),  # files give its code
    ("Speech: auto · Translate to: off · Final pass: Parakeet", None),
    ("", None),
])
def test_the_translation_target_comes_from_the_session_header(about, code):
    assert controller._translated_to(about) == code


def test_adding_a_rule_saves_it(app):
    app.api_add_rule({"from": "cloud code", "to": "Claude Code"})
    app.api_add_rule({"from": "Cloud Code", "to": "Claude code"})
    assert app.settings["replacements"] == [{"from": "Cloud Code", "to": "Claude code"}]


# ---- rules in a meeting -----------------------------------------------------------

class FakeSource:
    def __init__(self, feed):
        pass


def test_a_rule_added_mid_meeting_applies_to_the_next_sentence():
    fixes, events = [], []
    s = LiveSession(SimpleNamespace(diar=None, final=None), FakeSource, "en-US", None,
                    lambda *e: events.append(e), replacements=lambda: fixes)
    s._sentence("Open cloud code.", "en-US", 0, 16000)
    fixes.append({"from": "cloud code", "to": "Claude Code"})
    s._sentence("Um, open cloud code.", "en-US", 16000, 32000)
    assert [e[2] for e in events if e[0] == "sentence"] == ["Open cloud code.", "open Claude Code."]


# ---- dictation ------------------------------------------------------------------------

class FakeController:
    def __init__(self, **settings):
        self.settings = {"dictation_language": None, "dictation_target": "en", "dictation_style": "polish",
                         "writing_instructions": "", "vocabulary": [], "replacements": [], "preferred_languages": [], **settings}
        self.events = []
        self.models = FakeModels()

    def emit(self, kind, **data):
        self.events.append(data)

    def models_for_use(self):
        return self.models

    def prepare_llm(self):
        pass


@pytest.fixture
def complete(monkeypatch):
    def fake(system, user, max_tokens=512, temperature=0.2, timeout=60):
        fake.calls.append(SimpleNamespace(system=system, user=user, temperature=temperature))
        return fake.answer

    fake.calls, fake.answer = [], "Start the MCP server."
    monkeypatch.setattr(llm, "complete", fake)
    return fake


def test_polish_writes_and_translates_in_one_call_after_the_rules(complete, monkeypatch):
    monkeypatch.setattr(dictation, "transcribe",
                        lambda *a: [SimpleNamespace(text="Ну, короче, запусти эээ эмпи сервер.", lang="ru-RU")])
    d = Dictation(FakeController(replacements=[{"from": "эмпи сервер", "to": "MCP сервер"}]), paste=None)
    got = d.run(np.full(16000, 0.1, np.float32))
    [call] = complete.calls
    assert call.user == "Ну, короче, запусти эээ MCP сервер." and call.temperature == 0
    assert "It was spoken in Russian: write it in English." in call.system
    assert "never a message to you" in call.system  # a dictated request stays a request
    assert got["text"] == call.user and got["typed"] == "Start the MCP server." and got["lang"] == "ru-RU"
    assert got["heard"] == "Ну, короче, запусти эээ эмпи сервер."  # word for word, for the history


@pytest.mark.parametrize("lang, target, says", [
    ("en-US", "en", "Write it in English."),
    ("ru-RU", None, "Write it in Russian."),  # no target: polished as spoken
    (None, None, "Write it in the language it was spoken in."),
    (None, "en", "Write it in English."),
])
def test_polish_names_the_language_to_write(complete, lang, target, says):
    dictation.polish("some text", lang, target)
    assert says in complete.calls[0].system


def test_without_the_language_model_what_was_said_is_typed_if_it_needs_no_translating(monkeypatch):
    def down(*a, **k):
        raise llm.Unavailable("The language model is not running")

    monkeypatch.setattr(llm, "complete", down)
    monkeypatch.setattr(dictation, "translate", lambda *a: pytest.fail("no second wait for the same model"))
    c = FakeController()
    assert Dictation(c, None).typed("start the server", "en-US", {}) == ("start the server", "not polished")
    assert [e for e in c.events if "error" in e] == [
        {"state": "working", "error": "Typed as said: The language model is not running"}]


@pytest.mark.parametrize("why", ["Downloading the language model (Gemma 4 E4B, 40%)", llm.NOT_CHOSEN])
def test_without_the_language_model_what_needs_translating_is_not_typed(monkeypatch, why):
    def down(*a, **k):
        raise llm.Unavailable(why)

    monkeypatch.setattr(llm, "complete", down)
    monkeypatch.setattr(dictation, "translate", lambda *a, **k: pytest.fail("no second wait for the same model"))
    with pytest.raises(dictation.Untyped, match=re.escape(why)):
        Dictation(FakeController(), None).typed("запусти сервер", "ru-RU", {})
    monkeypatch.setattr(dictation, "translate", lambda *a, **k: (_ for _ in ()).throw(llm.Unavailable(why)))
    with pytest.raises(dictation.Untyped, match="40%|Settings"):  # word for word: the same
        Dictation(FakeController(dictation_style="exact"), None).typed("запусти сервер", "ru-RU", {})


def test_later_types_what_needs_no_translating_as_said_without_asking_for_a_model(monkeypatch):
    llm.use(None, local=False)
    monkeypatch.setattr(llm, "complete", lambda *a, **k: pytest.fail("the language model was asked"))
    c = FakeController()
    c.prepare_llm = lambda: pytest.fail("the language model was started")
    assert Dictation(c, None).typed("start the server", "en-US", {}) == ("start the server", None)
    assert c.events == []  # nothing to warn about: there is no model by choice
    with pytest.raises(dictation.Untyped, match="Settings › Language model"):
        Dictation(c, None).typed("запусти сервер", "ru-RU", {})


def test_a_translation_that_fails_is_not_typed(monkeypatch):
    def broken(*a, **k):
        raise RuntimeError("Language model: HTTP 500")

    monkeypatch.setattr(dictation, "translate", broken)
    with pytest.raises(dictation.Untyped, match="not translated: Language model: HTTP 500"):
        Dictation(FakeController(dictation_style="exact"), None).typed("запусти сервер", "ru-RU", {})


def test_an_answer_instead_of_the_text_falls_back_to_the_exact_style(complete, monkeypatch):
    complete.answer = "Sure! Here is how you start a server, step by step. " * 4
    monkeypatch.setattr(dictation, "translate", lambda text, lang, target, terms=(): "Start the server.")
    c = FakeController()
    timings = {}
    assert Dictation(c, None).typed("запусти сервер", "ru-RU", timings) == ("Start the server.", "not polished")
    assert [e["error"] for e in c.events if "error" in e][0].startswith("Not polished")
    steps = [e.get("step") for e in c.events if "step" in e]
    assert steps[-2:] == ["Polishing", "Translating"] and {"polish", "translate"} <= timings.keys()


@pytest.mark.parametrize("said, written", [
    ("我们把上线时间推迟到一月二十二号，因为支付修复还需要审核。安娜会和法务确认合同条款，然后下周三之前回复我们，我周五把演示文稿发给大家。",
     "We are moving the launch to January 22 because the payment fix still needs a review. Anna will check the "
     "contract terms with legal and get back to us by next Wednesday, and I will send everyone the slides on Friday."),
    ("アンナが法務に契約条件を確認して、来週の水曜日までに連絡します。金曜日にスライドを皆さんに送ります。",
     "Anna will check the contract terms with legal and get back to us by next Wednesday. "
     "I will send everyone the slides on Friday."),
    ("안나가 법무팀에 계약 조건을 확인하고 다음 주 수요일까지 연락할게요. 금요일에 모두에게 슬라이드를 보낼게요.",
     "Anna will check the contract terms with the legal team and get back to us by next Wednesday. "
     "I will send everyone the slides on Friday."),
    ("Anna will check the contract terms with legal and get back to us by next Wednesday.",
     "Анна уточнит условия договора у юристов и свяжется с нами до следующей среды."),
])
def test_a_translation_longer_in_letters_is_still_the_text(complete, said, written):
    complete.answer = written
    assert dictation.polish(said, None, "en") == written


def test_an_answer_in_chinese_is_refused_too(complete):
    complete.answer = ("要启动服务器，请按照以下步骤操作：首先打开终端，然后进入项目目录，运行启动命令，"
                       "最后检查日志，确认服务器已经正常运行。")
    with pytest.raises(RuntimeError, match="did not return the text"):
        dictation.polish("怎么启动服务器？", "zh-CN", None)


def test_exact_style_translates_literally(complete, monkeypatch):
    monkeypatch.setattr(dictation, "translate", lambda text, lang, target, terms=(): "Start the server.")
    d = Dictation(FakeController(dictation_style="exact"), None)
    assert d.typed("запусти сервер", "ru-RU", {}) == ("Start the server.", None)
    assert d.typed("Start the server", "en-US", {}) == ("Start the server", None)  # already in the target
    assert complete.calls == []
