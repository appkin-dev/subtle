import json
import os
import subprocess
import sys
import threading
import time
import urllib.error
import urllib.request
from pathlib import Path

import pytest

from subtle import llm, translate

# Stands in for llama-server: same flags, key from LLAMA_API_KEY, /health and
# /v1/chat/completions. It answers with what it was asked, as JSON. FAKE_EXIT
# makes it exit on start, FAKE_GPU_EXIT only on the GPU, FAKE_CRASH on a prompt.
FAKE_SERVER = r'''
import json, os, sys, time
from http.server import BaseHTTPRequestHandler, HTTPServer

args = sys.argv[1:]
with open(os.environ["FAKE_ARGS"], "w") as f:
    json.dump(args, f)
why = os.environ.get("FAKE_EXIT") or ("--device" not in args and os.environ.get("FAKE_GPU_EXIT"))
if why:
    print("loading model...")
    print(why)
    sys.exit(1)
key = os.environ["LLAMA_API_KEY"]
ready_at = time.monotonic() + float(os.environ.get("FAKE_DELAY", "0"))

class Handler(BaseHTTPRequestHandler):
    def log_message(self, *a):
        pass

    def send(self, code, body):
        data = json.dumps(body).encode()
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        if time.monotonic() < ready_at:
            return self.send(503, {"error": {"message": "Loading model"}})
        self.send(200, {"status": "ok"})

    def do_POST(self):
        if self.headers.get("Authorization") != "Bearer " + key:
            return self.send(401, {"error": {"message": "Invalid API Key"}})
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        if os.environ.get("FAKE_CRASH"):
            print(os.environ["FAKE_CRASH"], flush=True)
            os._exit(1)
        if body["messages"][-1]["content"] == "fail":
            return self.send(500, {"error": {"message": "boom"}})
        answer = "  " + json.dumps(body) + "\n"
        self.send(200, {"choices": [{"message": {"role": "assistant", "content": answer}}]})

HTTPServer(("127.0.0.1", int(args[args.index("--port") + 1])), Handler).serve_forever()
'''

ROOT = Path(__file__).parents[1]

posix_only = pytest.mark.skipif(sys.platform == "win32", reason="the fake server is a shell script")


@pytest.fixture
def fake(tmp_path, monkeypatch):
    """llm with the fake server in place of llama.cpp and the model, data in tmp_path."""
    script = tmp_path / "fake_server.py"
    script.write_text(FAKE_SERVER)
    exe = tmp_path / "llama-server"
    exe.write_text(f'#!/bin/sh\nexec "{sys.executable}" "{script}" "$@"\n')
    exe.chmod(0o755)
    monkeypatch.setenv("FAKE_ARGS", str(tmp_path / "args.json"))
    # A proxy that is not there, as a corporate one is not for 127.0.0.1: the local
    # server is reached all the same.
    for name in ("http_proxy", "HTTP_PROXY"):
        monkeypatch.setenv(name, "http://127.0.0.1:9")
    for name in ("no_proxy", "NO_PROXY"):
        monkeypatch.delenv(name, raising=False)
    monkeypatch.setattr(llm, "runtime", lambda progress: exe)
    monkeypatch.setattr(llm.catalog, "ensure", lambda spec, progress: tmp_path / spec.file)
    monkeypatch.setattr(llm.catalog, "data_dir", lambda: tmp_path)
    monkeypatch.setattr(llm, "integrated_graphics", lambda: False)  # a graphics card, whatever this computer has
    yield tmp_path
    llm.stop()


@posix_only
def test_complete_asks_the_started_server(fake):
    llm.start()
    assert llm.running()
    asked = json.loads(llm.complete("Be brief.", "hello", max_tokens=7, temperature=0.5))  # stripped
    assert asked["messages"] == [{"role": "system", "content": "Be brief."}, {"role": "user", "content": "hello"}]
    assert (asked["max_tokens"], asked["temperature"], asked["stream"]) == (7, 0.5, False)


@posix_only
def test_server_listens_locally_on_a_free_port_and_wants_its_key(fake):
    llm.start()
    args = json.loads((fake / "args.json").read_text())
    port = args[args.index("--port") + 1]
    assert args[args.index("--host") + 1] == "127.0.0.1"
    assert args[args.index("-m") + 1] == str(fake / llm.MODEL.file)
    assert args[args.index("-ngl") + 1] == "all"
    assert args[args.index("--spec-type") + 1] == "ngram-simple"
    assert llm._server.url == f"http://127.0.0.1:{port}"
    assert llm._server.key not in " ".join(args)  # in the environment, not on the command line
    req = urllib.request.Request(f"{llm._server.url}/v1/chat/completions", b"{}",
                                 {"Content-Type": "application/json", "Authorization": "Bearer wrong"})
    with pytest.raises(urllib.error.HTTPError) as refused:
        llm._direct.open(req, timeout=5)
    assert refused.value.code == 401


@posix_only
def test_the_local_server_is_not_asked_through_a_proxy(fake):
    llm.start()
    assert json.loads(llm.complete("", "hello"))["messages"][-1]["content"] == "hello"
    # urllib's default opener goes to the (dead) proxy. A fresh one: urlopen's is built
    # once, by whichever test asked first, with the proxy settings of that moment.
    with pytest.raises(urllib.error.URLError) as proxied:
        urllib.request.build_opener().open(f"{llm._server.url}/health", timeout=5)
    assert not isinstance(proxied.value, urllib.error.HTTPError)


@posix_only
def test_each_start_has_a_new_key(fake):
    llm.start()
    first = llm._server.key
    llm.stop()
    llm.start()
    assert llm._server.key != first and len(first) >= 32


@posix_only
def test_server_error_is_raised_with_its_message(fake):
    llm.start()
    with pytest.raises(RuntimeError, match="boom"):
        llm.complete("", "fail")


@posix_only
def test_unavailable_before_start_and_after_stop(fake):
    with pytest.raises(llm.Unavailable):
        llm.complete("", "hello")
    llm.start()
    llm.stop()
    assert not llm.running()
    with pytest.raises(llm.Unavailable):
        llm.complete("", "hello")


@posix_only
def test_crashed_server_is_unavailable_and_starts_again(fake):
    llm.start()
    llm._server.proc.kill()
    llm._server.proc.wait()
    assert not llm.running()
    with pytest.raises(llm.Unavailable, match="stopped"):
        llm.complete("", "hello")
    llm.start()
    assert json.loads(llm.complete("", "hello"))["messages"][-1]["content"] == "hello"


@posix_only
def test_server_that_exits_says_why(fake, monkeypatch):
    monkeypatch.setenv("FAKE_EXIT", "error: out of device memory")
    with pytest.raises(RuntimeError, match="out of device memory"):
        llm.start()
    with pytest.raises(llm.Unavailable, match="not running"):
        llm.complete("", "hello")


@posix_only
def test_a_server_that_exits_on_the_gpu_runs_on_the_cpu(fake, monkeypatch):
    monkeypatch.setenv("FAKE_GPU_EXIT", "error: out of device memory")
    llm.start()
    args = json.loads((fake / "args.json").read_text())
    assert args[args.index("--device") + 1] == "none" and "-ngl" not in args
    assert 1 <= int(args[args.index("-t") + 1]) <= 8  # more threads only slow the writing down
    assert int(args[args.index("-tb") + 1]) >= int(args[args.index("-t") + 1])  # the prompt: every core
    assert llm.on_cpu() == "error: out of device memory"
    assert "out of device memory" in (fake / "llama-server.log").read_text()  # the GPU's try stays in the log
    assert json.loads(llm.complete("", "hello"))["messages"][-1]["content"] == "hello"
    llm.stop()
    monkeypatch.delenv("FAKE_GPU_EXIT")
    llm.start()
    assert llm.on_cpu() is None  # the next start tries the GPU again


@posix_only
def test_on_integrated_graphics_it_runs_on_the_cpu_from_the_start(fake, monkeypatch):
    monkeypatch.setattr(llm, "integrated_graphics", lambda: True)
    monkeypatch.setenv("FAKE_GPU_EXIT", "the GPU was tried")
    llm.start()
    args = json.loads((fake / "args.json").read_text())
    assert args[args.index("--device") + 1] == "none" and llm.on_cpu() == llm.INTEGRATED
    assert "the GPU was tried" not in (fake / "llama-server.log").read_text()


@posix_only
def test_on_integrated_graphics_a_failed_start_is_not_tried_again(fake, monkeypatch):
    monkeypatch.setattr(llm, "integrated_graphics", lambda: True)
    monkeypatch.setenv("FAKE_EXIT", "error: not enough memory")
    with pytest.raises(RuntimeError, match="not enough memory"):
        llm.start()


def test_with_no_language_model_chosen_nothing_is_downloaded_started_or_asked(fake, monkeypatch):
    monkeypatch.setattr(llm, "runtime", lambda progress: pytest.fail("llama.cpp was downloaded"))
    llm.use(None, local=False)
    assert not llm.chosen() and not llm.local() and llm.name() == "no language model"
    with pytest.raises(llm.Unavailable, match="Settings › Language model"):
        llm.download()
    with pytest.raises(RuntimeError, match="Settings › Language model"):
        llm.start()
    with pytest.raises(llm.Unavailable, match="Settings › Language model"):
        llm.complete("", "hello")
    assert not llm.running()


@posix_only
def test_a_crash_on_the_first_prompt_is_a_failed_start(fake, monkeypatch):
    monkeypatch.setenv("FAKE_CRASH", "GGML_ASSERT failed")
    with pytest.raises(RuntimeError, match="GGML_ASSERT"):  # not Unavailable: that means stop() came
        llm.start()
    assert not llm.running()


@posix_only
def test_complete_does_not_wait_for_a_download(fake, monkeypatch):
    halfway, finish = threading.Event(), threading.Event()

    def download(spec, progress):
        progress(50, 100)
        halfway.set()
        finish.wait(10)
        return fake / spec.file

    monkeypatch.setattr(llm.catalog, "ensure", download)
    seen = []
    starter = threading.Thread(target=llm.start, args=(lambda spec, done, total: seen.append((spec, done, total)),))
    starter.start()
    assert halfway.wait(5)
    asked = time.monotonic()
    with pytest.raises(llm.Unavailable, match=f"Downloading the language model \\({llm.MODEL.name}, 50%\\)"):
        llm.complete("", "hello", timeout=10)
    assert time.monotonic() - asked < 1
    assert seen == [(llm.MODEL, 50, 100)]  # the caller's progress (the UI's) still comes
    finish.set()
    starter.join(10)
    assert json.loads(llm.complete("", "hello"))["messages"][-1]["content"] == "hello"


@posix_only
def test_with_nothing_to_download_a_start_is_no_download(fake, monkeypatch):
    for f in (llm._exe(), fake / "models" / llm.MODEL.file):
        f.parent.mkdir(parents=True)
        f.touch()
    monkeypatch.setenv("FAKE_DELAY", "0.5")
    starter = threading.Thread(target=llm.start)
    starter.start()
    while llm._state == "stopped":
        time.sleep(0.001)
    assert llm._state == "starting"  # never "downloading", which would fail a prompt sent now
    starter.join(10)


@posix_only
def test_complete_waits_for_a_server_that_is_starting(fake, monkeypatch):
    monkeypatch.setenv("FAKE_DELAY", "0.5")
    starter = threading.Thread(target=llm.start)
    starter.start()
    while llm._state != "starting":
        time.sleep(0.01)
    assert json.loads(llm.complete("", "hello", timeout=10))["messages"][-1]["content"] == "hello"
    starter.join()


@posix_only
def test_stop_during_the_download_cancels_the_launch(fake, monkeypatch):
    def download(spec, progress):
        llm.stop()  # the models were unloaded meanwhile
        return fake / spec.file

    monkeypatch.setattr(llm.catalog, "ensure", download)
    with pytest.raises(llm.Unavailable):
        llm.start()
    assert not (fake / "args.json").exists()  # no server was launched
    assert not llm.running()


@posix_only
def test_the_server_ends_with_subtle(fake):
    """Killed outright, with no chance to stop it: as a native crash would."""
    script = ("import sys; from pathlib import Path; from subtle import llm\n"
              f"s = llm.Server(Path({str(fake / 'llama-server')!r}), Path('m.gguf'), Path({str(fake / 'log')!r}))\n"
              "s.wait_ready(10); print(s.proc.pid, flush=True); import time; time.sleep(60)")
    subtle = subprocess.Popen([sys.executable, "-c", script], stdout=subprocess.PIPE, text=True, cwd=ROOT)
    pid = int(subtle.stdout.readline())
    subtle.kill()
    subtle.wait()
    for _ in range(100):
        try:
            os.kill(pid, 0)
            with open(f"/proc/{pid}/stat") as f:  # ended, but nobody has asked how yet
                if f.read().rsplit(")", 1)[1].split()[0] == "Z":
                    return
        except (OSError, FileNotFoundError):
            return
        time.sleep(0.05)
    pytest.fail("it still runs")


@pytest.mark.parametrize("system, processor, ends", [
    ("win32", "AMD64", "win-vulkan-x64.zip"), ("linux", "x86_64", "ubuntu-vulkan-x64.tar.gz"),
    ("darwin", "arm64", "macos-arm64.tar.gz"), ("darwin", "x86_64", "macos-x64.tar.gz")])
def test_each_system_gets_its_own_llama_cpp(system, processor, ends):
    spec = llm._runtime(system, processor)
    assert spec.file == f"llama-{llm.BUILD}-bin-{ends}" and spec.url.endswith(spec.file) and len(spec.sha256) == 64


@pytest.mark.skipif(sys.platform != "win32", reason="Windows job objects")
def test_server_process_sits_in_a_job_that_kills_it_with_us():
    import ctypes

    proc = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(30)"],
                            creationflags=subprocess.CREATE_NO_WINDOW)
    try:
        llm._tie_to_us(proc)
        inside = ctypes.c_int()
        assert ctypes.windll.kernel32.IsProcessInJob(int(proc._handle), ctypes.c_void_p(llm._job),
                                                     ctypes.byref(inside))
        assert inside.value
    finally:
        proc.kill()


def test_a_computer_llama_cpp_is_not_built_for_says_so(monkeypatch):
    monkeypatch.setattr(llm.sys, "platform", "linux")
    monkeypatch.setattr(llm.platform, "machine", lambda: "riscv64")
    with pytest.raises(RuntimeError, match="riscv64"):
        llm.runtime()


@posix_only
def test_llama_cpp_is_unpacked_from_its_archive(tmp_path, monkeypatch):
    """A tar with links in it, its programs still programs."""
    folder = tmp_path / f"llama-{llm.BUILD}"
    folder.mkdir()
    (folder / "llama-server").write_text("#!/bin/sh\necho hello\n")
    (folder / "llama-server").chmod(0o755)
    (folder / "lib.so").symlink_to("llama-server")
    archive = tmp_path / "data" / llm.RUNTIME.file
    archive.parent.mkdir()
    subprocess.run(["tar", "-czf", archive, "-C", tmp_path, folder.name], check=True)
    monkeypatch.setattr(llm.catalog, "data_dir", lambda: tmp_path / "data")
    monkeypatch.setattr(llm.catalog, "ensure", lambda spec, progress: archive)
    exe = llm.runtime()
    assert subprocess.run([exe], capture_output=True, text=True).stdout == "hello\n"
    assert (exe.parent / "lib.so").is_symlink() and not archive.exists()


# ---- the controller's side -----------------------------------------------------


@pytest.fixture
def controller(tmp_path, monkeypatch):
    """A Controller with the speech models unloaded and a stand-in language model."""
    from subtle.controller import Controller

    monkeypatch.setattr(llm.catalog, "data_dir", lambda: tmp_path)
    up = []
    monkeypatch.setattr(llm, "start", lambda progress: up.append(True))
    monkeypatch.setattr(llm, "stop", up.clear)
    monkeypatch.setattr(llm, "running", lambda: bool(up))
    monkeypatch.setattr(llm, "on_cpu", lambda: None)
    c = Controller()
    c.events = []
    c.listeners.append(c.events.append)
    yield c, up
    if c.unload_timer:
        c.unload_timer.cancel()


def test_retry_starts_the_language_model_and_the_idle_time_frees_it(controller):
    c, up = controller
    c.api_retry_translator()
    deadline = time.monotonic() + 5
    while c.unload_timer is None and time.monotonic() < deadline:  # set by after_use, last in the retry
        time.sleep(0.01)
    assert c.unload_timer is not None and up and c.translator == "ready"
    c.unload_timer.cancel()
    c.unload_timer.function()  # the idle time is up
    assert not up and c.translator == "idle"


def test_a_language_model_on_the_cpu_says_so(controller, monkeypatch):
    c, up = controller
    monkeypatch.setattr(llm, "on_cpu", lambda: "error: out of device memory")
    c._prepare_translator()
    assert c.translator == "ready"  # it works, slower
    said = [e["message"] for e in c.events if e["type"] == "error"]
    assert said and "CPU" in said[0] and "out of device memory" in said[0]


# ---- translation ---------------------------------------------------------------


def test_prompt_names_the_languages_and_puts_context_before_the_text():
    p = translate.prompt("Ship it.", "en-US", "ru", ["We fixed the cleanup job.", "Tests pass."])
    assert p.startswith("You are a professional English (en) to Russian (ru) translator in a live meeting. ")
    assert "Earlier in the meeting:\nWe fixed the cleanup job.\nTests pass.\n\n" in p
    assert p.endswith("Produce only the Russian translation of the following English text, without any "
                      "additional explanations or commentary:\n\n\nShip it.")
    assert "Earlier" not in translate.prompt("Ship it.", None, "de")
    assert "the original (auto) to German (de)" in translate.prompt("Ship it.", None, "de")


def test_translate_asks_the_local_model_deterministically(monkeypatch):
    asked = []
    monkeypatch.setattr(llm, "complete", lambda *a, **kw: asked.append((a, kw)) or "Отправляем.")
    assert translate.translate("Ship it.", "en-US", "ru") == "Отправляем."
    (system, user), kw = asked[0]
    assert system == "" and user.endswith("\n\n\nShip it.")
    assert kw["temperature"] == 0 and kw["max_tokens"] == 64 + 3 * len("Ship it.")


def test_an_api_or_cli_gets_the_line_and_answers_in_tags(monkeypatch):
    asked = []
    monkeypatch.setattr(llm, "remote", lambda: object())
    monkeypatch.setattr(llm, "complete", lambda *a, **kw: asked.append(a) or "<t>Отправляем.</t>")
    assert translate.translate("Ship it.", "en-US", "ru", ["Tests pass."], terms=["Zed"]) == "Отправляем."
    system, user = asked[0]
    assert "into Russian" in system and "English, as speech recognition heard it" in system and "Zed." in system
    assert user.endswith("Tests pass.\n\n<line>Ship it.</line>")
    translate.translate("Ship it.", None, "de")
    assert "in any language, as speech" in asked[1][0] and asked[1][1] == "<line>Ship it.</line>"


@pytest.mark.parametrize("answer", [
    "Отправляем завтра.",
    "<t>Отправляем завтра.</t>",
    "We ship it tomorrow\n\n<t>Отправляем завтра.</t>",
    "<t>Отправляем завтра.",
    "We ship it tomorrow\n\n\nОтправляем завтра.",
    "Russian translation:\n\nОтправляем завтра.",
    "Перевод на русский: Отправляем завтра.",
    "<t></t>We ship it <t>Отправляем завтра.</t>",
    "Отправляем завтра.</t>",
    "<br>\nОтправляем завтра.",
    "We ship it tomorrow\n\n<system-reminder>\nNot part of this.\n</system-reminder>\nОтправляем завтра.",
])
def test_only_the_translation_is_kept_of_an_answer(answer):
    assert translate.tidy("we ship it tomorrow", answer) == "Отправляем завтра."


@pytest.mark.parametrize("translation", [
    "Нам нужен перевод к 15:00", "Банковский перевод идёт 3:1", "Вот что мы сделаем: отправим завтра.",
    "Перевод работает так: вы отправляете строку."])
def test_a_translation_is_never_cut_at_its_own_words(translation):
    assert translate.tidy("a transfer", translation) == translation
    assert translate.tidy("a transfer", f"<t>Перевод: {translation}</t>") == f"Перевод: {translation}"
    assert translate.tidy("Translation: a transfer", f"Перевод: {translation}") == f"Перевод: {translation}"


def test_all_of_a_translation_given_in_pieces_is_kept():
    assert translate.tidy("Yes. Tomorrow.", "<t>Да.</t> <t>Отправим завтра.</t>") == "Да. Отправим завтра."
    assert translate.tidy("Here is the plan.", "Вот что мы сделаем:\nотправим.") == "Вот что мы сделаем: отправим."


def test_no_translation_after_two_tries_is_an_error(monkeypatch):
    answers = iter(["<system-reminder>nothing", "<t>Да.</t>", "", "<t></t>"])
    monkeypatch.setattr(llm, "remote", lambda: object())
    monkeypatch.setattr(llm, "complete", lambda *a, **kw: next(answers))
    assert translate.translate("Yes.", "en-US", "ru") == "Да."
    with pytest.raises(RuntimeError, match="no translation"):
        translate.translate("Yes.", "en-US", "ru")


def test_the_local_models_answer_is_taken_as_it_is(monkeypatch):
    monkeypatch.setattr(llm, "complete", lambda *a, **kw: "Перевод: завтра.")
    assert translate.translate("The transfer is tomorrow.", "en-US", "ru") == "Перевод: завтра."


def run_translator(monkeypatch, answer, sentences, target="ru"):
    """Feed `sentences` ((text, lang)) through a Translator whose model answers
    with answer(text, earlier); returns (results, the calls made)."""
    calls = []

    def fake(text, lang, tgt, earlier=(), timeout=20, terms=()):
        calls.append((text, list(earlier)))
        return answer(text, list(earlier))

    monkeypatch.setattr(translate, "translate", fake)
    results = []
    tr = translate.Translator(target, lambda i, text, error: results.append((i, text, error)))
    for i, (text, lang) in enumerate(sentences):
        tr.submit(i, text, lang)
    tr.close()
    tr.thread.join(5)
    return results, calls


def test_context_goes_with_whole_sentences_only(monkeypatch):
    _, calls = run_translator(monkeypatch, lambda text, earlier: "перевод", [
        ("First one.", "en-US"), ("Second one.", "en-US"), ("and then the", "en-US"), ("Third one.", "en-US")])
    assert calls == [("First one.", []), ("Second one.", ["First one."]),
                     ("and then the", []), ("Third one.", ["Second one.", "and then the"])]


def test_context_that_bleeds_in_is_dropped(monkeypatch):
    def answer(text, earlier):
        return "очень длинный перевод контекста и текста вместе " * 3 if earlier else "коротко"

    results, calls = run_translator(monkeypatch, answer, [("First one.", "en-US"), ("Short.", "en-US")])
    assert results[1] == (1, "коротко", None)
    assert calls[-1] == ("Short.", [])


def test_target_language_and_echoes_are_not_shown_as_translations(monkeypatch):
    results, calls = run_translator(monkeypatch, lambda text, earlier: text, [
        ("Привет, коллеги.", "ru-RU"),        # already Russian: not even asked
        ("Привет еще раз", None),             # unknown language, the model echoes it
    ])
    assert results == [(0, None, None), (1, None, None)]
    assert [c[0] for c in calls] == ["Привет еще раз"]


def test_a_failed_line_does_not_stop_the_translator(monkeypatch):
    def answer(text, earlier):
        if text == "bad":
            raise llm.Unavailable("The language model is not running")
        return "хорошо"

    results, _ = run_translator(monkeypatch, answer, [("bad", "en-US"), ("good", "en-US")])
    assert results == [(0, None, "The language model is not running"), (1, "хорошо", None)]


def test_prepare_says_why_the_model_is_not_ready(monkeypatch):
    def fail(progress):
        raise RuntimeError("llama-server exited (1): out of memory")

    monkeypatch.setattr(llm, "start", fail)
    assert translate.prepare() == "llama-server exited (1): out of memory"
    monkeypatch.setattr(llm, "start", lambda progress: None)
    assert translate.prepare() is None



def test_the_vocabulary_reaches_the_translator():
    from subtle.translate import prompt
    assert "kept as written: Liquid, SLO." in prompt("we wait for liquid", "en-US", "ru", terms=("Liquid", "SLO"))
    assert "kept as written" not in prompt("we wait for liquid", "en-US", "ru")
