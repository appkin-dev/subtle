"""The local language model: Gemma 4 E4B in llama.cpp's llama-server.

The server runs hidden on 127.0.0.1 with a random port and API key, all layers
on the GPU (Vulkan; Metal on a Mac; the CPU without one, or when the GPU cannot take it). On
Windows it sits in a job object, elsewhere a small shell script waits beside it, so it dies
with Subtle however Subtle ends, a native crash included. llama.cpp and the model are downloaded on first use, pinned and checked by SHA-256 like
the speech models. Anything that needs a general instruct model asks `complete()`.

Unless the user chose an API they hold a key for (cloud.py, `use()`), or an agent
CLI they signed in to (harness.py): then every request goes there, and the local
server is neither downloaded nor started. Or
neither yet (the first start's "Later"): then nothing is downloaded and every
request is Unavailable, saying where to choose.
"""

from __future__ import annotations

import json
import os
import platform
import secrets
import shutil
import socket
import subprocess
import sys
import tarfile
import threading
import time
import urllib.error
import urllib.request
import zipfile
from pathlib import Path

from . import cloud, harness, models as catalog
from .system import integrated_graphics

BUILD = "b12774"  # the build llama.cpp's v1.1.0 release points to
RUNTIMES = {  # (system, processor) -> what its archive is called, its SHA-256 and size
    ("win32", "AMD64"): ("win-vulkan-x64.zip",
                         "d29a16265d26ef7598209caaf1a544cbfa6abe2858c24b0ce4ae6bff87a76f22", 39160850),
    ("linux", "x86_64"): ("ubuntu-vulkan-x64.tar.gz",
                          "75b7044df1232bd5bc78ffc753f14a5a44d9f3b5c67228b6103705c57084d02d", 37166104),
    ("darwin", "arm64"): ("macos-arm64.tar.gz",
                          "70311c4751ed3221e63f47769327dd088d7400f76dcfb81c66ec843db165814d", 16889601),
    ("darwin", "x86_64"): ("macos-x64.tar.gz",
                           "0368e3dbdae70065a928c130aa235efc84090bb7817c3267998f00df4e6ed862", 12619002),
}


def _runtime(system: str, processor: str) -> catalog.Spec:
    # Windows on ARM runs the x64 one, as it runs Subtle; a system with none is told so in runtime().
    name, sha256, size = RUNTIMES.get((system, processor)) or RUNTIMES["win32", "AMD64"]
    file = f"llama-{BUILD}-bin-{name}"
    return catalog.Spec(f"llama.cpp-{BUILD}", f"llama.cpp {BUILD}", "runtime", "ggml-org/llama.cpp", BUILD, file,
                        sha256, size, source=f"https://github.com/ggml-org/llama.cpp/releases/download/{BUILD}/{file}")


RUNTIME = _runtime(sys.platform, platform.machine())
MODEL = catalog.BY_ID[catalog.LLM]
CONTEXT = 16384      # tokens, shared by the slots: an hour of transcript fits
SLOTS = 2            # a short request need not wait behind a long one
START_TIMEOUT = 300  # s: loading 5 GB from a slow disk
# Every layer in VRAM. llama.cpp cannot fit them to what is free: on Windows, Vulkan
# reports the same free memory whatever other apps hold. When they hold too much (a
# game, the desktop after one), Windows keeps part of the model in RAM instead, and
# writing is 5-7 times slower.
GPU = ["-ngl", "all"]
CPU = ["--device", "none"]  # no GPU at all (-ngl 0 would still offload big batches to it)
# For what runs on the CPU (all of it, or the layers the GPU had no room for). Writing
# waits on memory, not arithmetic: past ~8 threads it only gets slower (a 24-core Core
# Ultra 7: 11 tokens/s on all cores, 13 on 8). Reading the prompt is arithmetic: every core.
THREADS = ["-t", str(min(8, os.cpu_count() or 8)), "-tb", str(os.cpu_count() or 8)]
# A polished dictation is mostly the dictation again: guess the next tokens from what
# the prompt already has and check a few at once. Same output, 20% (GPU) to 30% (CPU) faster.
SPECULATE = ["--spec-type", "ngram-simple", "--spec-ngram-simple-size-n", "3", "--spec-ngram-simple-size-m", "16"]

# The server is on this machine: never ask it through a proxy. urllib's default
# opener takes Windows' proxy settings, whose "<local>" exception skips names
# without a dot only, so 127.0.0.1 would go to a corporate proxy.
_direct = urllib.request.build_opener(urllib.request.ProxyHandler({}))


class Unavailable(Exception):
    """The language model is not running: not started, stopped, still downloading, or none chosen."""


NOT_CHOSEN = "No language model chosen: pick one in Settings › Language model"
# Why it runs on the CPU from the start: integrated graphics have no memory of their own,
# and the 5 GB it would take there is shared memory the speech models run in.
INTEGRATED = "this computer has integrated graphics only"


class Server:
    """One llama-server process: `exe` serving the GGUF `model`, its output in `log`.
    On the GPU, or on the CPU if `cpu` says why not (the log then keeps the GPU's try)."""

    def __init__(self, exe: Path, model: Path, log: Path, cpu: str | None = None):
        with socket.socket() as s:  # a free port; llama-server binds it right after
            s.bind(("127.0.0.1", 0))
            port = s.getsockname()[1]
        self.url = f"http://127.0.0.1:{port}"
        self.key = secrets.token_urlsafe(24)  # in the environment: other programs can read command lines
        self.log = log
        self.cpu = cpu
        args = [str(exe), "-m", str(model), "--host", "127.0.0.1", "--port", str(port),
                *(CPU if cpu else GPU), *THREADS, *SPECULATE,
                "-c", str(CONTEXT), "-np", str(SLOTS), "-kvu", "--reasoning", "off", "--no-ui"]
        with open(log, "ab" if cpu else "wb") as out:
            self.proc = subprocess.Popen(
                args, stdin=subprocess.DEVNULL, stdout=out, stderr=subprocess.STDOUT,
                env={**os.environ, "LLAMA_API_KEY": self.key},
                creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
        if sys.platform == "win32":
            _tie_to_us(self.proc)
        else:  # ends it when its stdin closes: when stop() does that, or Subtle ends, however it does
            self.leash = subprocess.Popen(["/bin/sh", "-c", f"read _; kill -9 {self.proc.pid}"], stdin=subprocess.PIPE,
                                          stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, start_new_session=True)

    def wait_ready(self, timeout: float = START_TIMEOUT) -> None:
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if self.proc.poll() is not None:
                raise RuntimeError(f"llama-server exited ({self.proc.returncode}): {self.last_words()}")
            try:
                with _direct.open(f"{self.url}/health", timeout=2):
                    return
            except OSError:  # not listening yet, or 503 while the model loads
                time.sleep(0.25)
        raise RuntimeError(f"llama-server did not start in {timeout:.0f} s")

    def last_words(self) -> str:
        """The last line the server wrote: why it stopped."""
        try:
            lines = self.log.read_text(encoding="utf-8", errors="replace").strip().splitlines()
        except OSError:
            return "no log"
        return lines[-1] if lines else "no output"

    def stop(self) -> None:
        if sys.platform != "win32":  # first: the server's process id may become another's
            self.leash.kill()
            self.leash.stdin.close()
            self.leash.wait(timeout=10)
        self.proc.kill()  # nothing to save: the model is read-only
        self.proc.wait(timeout=10)


_job = None  # Windows job object, open for as long as Subtle runs


def _tie_to_us(proc: subprocess.Popen) -> None:
    """Put `proc` in a job object that kills it once the job's last handle
    closes, which Windows does when Subtle ends, however it ends."""
    global _job
    import ctypes
    from ctypes import wintypes

    class Basic(ctypes.Structure):
        _fields_ = [("PerProcessUserTimeLimit", ctypes.c_int64), ("PerJobUserTimeLimit", ctypes.c_int64),
                    ("LimitFlags", wintypes.DWORD), ("MinimumWorkingSetSize", ctypes.c_size_t),
                    ("MaximumWorkingSetSize", ctypes.c_size_t), ("ActiveProcessLimit", wintypes.DWORD),
                    ("Affinity", ctypes.c_size_t), ("PriorityClass", wintypes.DWORD),
                    ("SchedulingClass", wintypes.DWORD)]

    class Extended(ctypes.Structure):
        _fields_ = [("BasicLimitInformation", Basic), ("IoInfo", ctypes.c_uint64 * 6),
                    ("ProcessMemoryLimit", ctypes.c_size_t), ("JobMemoryLimit", ctypes.c_size_t),
                    ("PeakProcessMemoryUsed", ctypes.c_size_t), ("PeakJobMemoryUsed", ctypes.c_size_t)]

    kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel32.CreateJobObjectW.restype = wintypes.HANDLE
    kernel32.CreateJobObjectW.argtypes = [ctypes.c_void_p, wintypes.LPCWSTR]
    kernel32.SetInformationJobObject.argtypes = [wintypes.HANDLE, ctypes.c_int, ctypes.c_void_p, wintypes.DWORD]
    kernel32.AssignProcessToJobObject.argtypes = [wintypes.HANDLE, wintypes.HANDLE]
    try:
        if _job is None:
            job = kernel32.CreateJobObjectW(None, None)
            if not job:
                raise ctypes.WinError(ctypes.get_last_error())
            limits = Extended()
            limits.BasicLimitInformation.LimitFlags = 0x2000  # JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
            if not kernel32.SetInformationJobObject(job, 9, ctypes.byref(limits), ctypes.sizeof(limits)):
                raise ctypes.WinError(ctypes.get_last_error())  # 9: JobObjectExtendedLimitInformation
            _job = job
        if not kernel32.AssignProcessToJobObject(_job, int(proc._handle)):
            raise ctypes.WinError(ctypes.get_last_error())
    except OSError:
        proc.kill()  # a server that could outlive Subtle is not run at all
        raise


_changed = threading.Condition()  # guards the six below, notified when _state changes
_state = "stopped"                # stopped | downloading | starting | ready
_server: Server | None = None
_stops = 0                        # stop() calls so far: a start that sees it change gives up
_fetched = ""                     # while downloading: which file, how far ("Gemma 4 E4B, 40%")
_remote: cloud.Provider | harness.Harness | None = None  # the API or CLI that answers instead, if chosen
_local = True                     # without one: the local model may be used (not "none chosen")
_failure: str | None = None       # why that API could not answer last time; None once it does
_starting = threading.Lock()      # one start at a time


def use(provider: cloud.Provider | harness.Harness | None, local: bool = True) -> None:
    """Send every request to `provider`, an API the user holds a key for or a CLI, or to
    the local model (None), unless `local` is off: then to none. An API taking over
    stops the local server: its memory is free for the speech models."""
    global _remote, _failure, _local
    with _changed:
        _remote, _failure, _local = provider, None, local or provider is not None
        _changed.notify_all()
    if provider is not None or not local:
        stop()


def chosen() -> bool:
    """A language model is chosen: an API, or the local one."""
    with _changed:
        return _local


def local() -> bool:
    """The local model is the one chosen."""
    with _changed:
        return _remote is None and _local


def remote() -> cloud.Provider | harness.Harness | None:
    with _changed:
        return _remote


def failure() -> str | None:
    """Why the API in use could not answer its last request (a refused key, no quota,
    offline); None while it answers, and for the local model."""
    with _changed:
        return _failure


def _answered(provider: cloud.Provider | harness.Harness, failure: str | None) -> None:
    global _failure
    with _changed:
        if _remote is provider:  # not one chosen since
            _failure = failure


def name() -> str:
    """The model that answers, as the user knows it: "Gemma 4 E4B", "claude-opus-5-5 · Anthropic",
    "haiku · Claude Code"."""
    provider = remote()
    if provider is None:
        return MODEL.name if chosen() else "no language model"
    return f"{provider.model} · {provider.name}" if provider.model else provider.name


def _exe() -> Path:
    folder = catalog.data_dir() / "llama.cpp" / BUILD
    return folder / "llama-server.exe" if sys.platform == "win32" else folder / f"llama-{BUILD}" / "llama-server"


def downloaded() -> bool:
    """Everything start() needs is here: it starts in seconds, not after a download."""
    return _exe().exists() and catalog.downloaded(MODEL)


def download(progress=lambda spec, done, total: None) -> None:
    """Fetch what start() needs without starting it."""
    if not chosen():
        raise Unavailable(NOT_CHOSEN)
    runtime(lambda done, total: progress(RUNTIME, done, total))
    catalog.ensure(MODEL, lambda done, total: progress(MODEL, done, total))


_unpacking = threading.Lock()  # a download at start-up and a start may both get here


def runtime(progress=lambda done, total: None) -> Path:
    """llama-server of the pinned build, downloaded and unpacked on first use."""
    if sys.platform != "win32" and (sys.platform, platform.machine()) not in RUNTIMES:
        raise RuntimeError(f"The language model does not run on this computer ({platform.machine()})")
    exe = _exe()
    with _unpacking:
        if not exe.exists():
            _unpack(catalog.data_dir() / "llama.cpp" / BUILD, progress)
    return exe


def _unpack(folder: Path, progress) -> None:
    archive = catalog.ensure(RUNTIME, progress)
    part = folder.with_name(BUILD + ".part")
    shutil.rmtree(part, ignore_errors=True)
    with (zipfile.ZipFile(archive) if archive.suffix == ".zip" else tarfile.open(archive)) as z:
        z.extractall(part, **({} if archive.suffix == ".zip" else {"filter": "data"}))
    shutil.rmtree(folder, ignore_errors=True)
    part.replace(folder)
    archive.unlink()


def start(progress=lambda spec, done, total: None) -> None:
    """Download what is missing, start the server and wait until it answers.
    Returns at once if it runs already, or an API answers instead. Raises
    Unavailable if stop() came meanwhile, anything else if it could not start
    (RuntimeError(NOT_CHOSEN) when no language model is chosen)."""
    global _state, _server, _fetched
    if remote() is not None:
        return
    if not chosen():
        raise RuntimeError(NOT_CHOSEN)
    with _starting:
        with _changed:
            if _state == "ready" and _server.proc.poll() is None:
                return
            here = downloaded()
            crashed, _server, stops = _server, None, _stops
            _state, _fetched = "starting" if here else "downloading", ""
        if crashed is not None:
            crashed.stop()
        try:
            _launch(stops, progress)
        except Exception as e:
            with _changed:
                if _stops != stops:  # stop() came meanwhile and set the state
                    raise Unavailable(STOPPED) from None
                server, _server, _state = _server, None, "stopped"
                _changed.notify_all()
            if server is not None:
                server.stop()
            if isinstance(e, Unavailable):  # it crashed on its first prompt: a failed start, not a stop
                raise RuntimeError(str(e)) from e
            raise


STOPPED = "The language model was stopped while it started"


def _launch(stops: int, progress) -> None:
    global _state
    exe = runtime(lambda done, total: _fetching(RUNTIME, done, total, progress))
    model = catalog.ensure(MODEL, lambda done, total: _fetching(MODEL, done, total, progress))
    cpu = INTEGRATED if integrated_graphics() else None
    try:
        _serve(stops, exe, model, cpu)
    except Exception:
        with _changed:
            failed = _server
        if cpu or failed is None or failed.proc.poll() is None:  # on the CPU already, stopped meanwhile, or it hangs
            raise
        # It exited on the GPU: mostly no room left there after the speech models.
        # The CPU is slower, but it has the memory.
        _serve(stops, exe, model, cpu=failed.last_words())
    with _changed:
        if _stops != stops:
            raise Unavailable(STOPPED)
        _state = "ready"
        _changed.notify_all()


def _fetching(spec: catalog.Spec, done: int, total: int, progress) -> None:
    global _fetched
    with _changed:
        _fetched = f"{spec.name}, {int(done * 100 / max(total, 1))}%"
    progress(spec, done, total)


def _serve(stops: int, exe: Path, model: Path, cpu: str | None = None) -> None:
    """Launch a server on the GPU (or the CPU, `cpu` saying why) and wait until it answers."""
    global _state, _server
    with _changed:
        if _stops != stops:
            raise Unavailable(STOPPED)
        _state = "starting"
        _changed.notify_all()
        server = _server = Server(exe, model, catalog.data_dir() / "llama-server.log", cpu)
    server.wait_ready()
    # A prompt as long as a real one: the first one compiles the GPU kernels for
    # it, which takes seconds.
    _ask(server, "Reply with the last word.", "The quick brown fox jumps over the lazy dog. " * 15, 4, 0.0, 120)


def stop() -> None:
    """Stop the local server, or the start under way (an API in use stays). Safe to call any time."""
    global _state, _server, _stops
    with _changed:
        server, _server, _state = _server, None, "stopped"
        _stops += 1
        _changed.notify_all()
    if server is not None:
        server.stop()


def running() -> bool:
    """complete() answers now: an API is chosen, or the local server is up."""
    with _changed:
        return _remote is not None or (_state == "ready" and _server.proc.poll() is None)


def on_cpu() -> str | None:
    """Why the running server is on the CPU: INTEGRATED, or the GPU's last words. None on the GPU."""
    with _changed:
        return _server.cpu if _state == "ready" else None


def complete(system: str, user: str, max_tokens: int = 512, temperature: float = 0.2,
             timeout: float = 60, schema: dict | None = None, effort: str | None = "low") -> str:
    """The model's answer to `user` under the instructions in `system` (which may
    be empty). With a JSON `schema` the answer is JSON shaped by it (llama.cpp
    turns it into a grammar; output cut at `max_tokens` is still cut). Waits up
    to `timeout` for a server that is still starting; raises Unavailable when
    none is running, or while it downloads: that takes minutes on a slow link.

    An API (use()) takes neither `max_tokens` nor `temperature`: its models may
    think first, which no cap sized to the answer leaves room for, and reasoning
    models reject a temperature. It takes `effort` instead: how hard such a model
    thinks ("low" for a sentence, "medium" for notes; None: the model's default).
    Unavailable when the API cannot answer at all (no key, refused, offline)."""
    with _changed:
        provider, local_ok = _remote, _local
    if not local_ok:
        raise Unavailable(NOT_CHOSEN)
    if provider is not None:
        ask = harness.ask if isinstance(provider, harness.Harness) else cloud.ask
        try:
            answer = ask(provider, system, user, schema, effort, timeout)
        except cloud.Unreachable as e:
            _answered(provider, str(e))
            raise Unavailable(str(e)) from None
        _answered(provider, None)
        return answer
    with _changed:
        if _state == "downloading":
            raise Unavailable(f"Downloading the language model ({_fetched})" if _fetched
                              else "Downloading the language model")
        if not _changed.wait_for(lambda: _state != "starting", timeout):
            raise Unavailable("The language model is still loading")
        server = _server if _state == "ready" else None
    if server is None:
        raise Unavailable("The language model is not running")
    return _ask(server, system, user, max_tokens, temperature, timeout, schema)


def _ask(server: Server, system: str, user: str, max_tokens: int, temperature: float, timeout: float,
         schema: dict | None = None) -> str:
    body = {
        "messages": [{"role": "system", "content": system}, {"role": "user", "content": user}],
        "max_tokens": max_tokens,
        "temperature": temperature,
        "stream": False,
    }
    if schema is not None:
        body["response_format"] = {"type": "json_schema", "json_schema": {"name": "answer", "schema": schema}}
    req = urllib.request.Request(f"{server.url}/v1/chat/completions", json.dumps(body).encode(),
                                 {"Content-Type": "application/json", "Authorization": f"Bearer {server.key}"})
    try:
        with _direct.open(req, timeout=timeout) as r:
            content = json.load(r)["choices"][0]["message"]["content"]
    except urllib.error.HTTPError as e:
        raise RuntimeError(f"Language model: {_reason(e)}") from e
    except (urllib.error.URLError, ConnectionError) as e:  # it was stopped, or it crashed
        try:
            server.proc.wait(timeout=2)  # a crash drops the connection a moment before the process ends
        except subprocess.TimeoutExpired:
            raise Unavailable(f"The language model does not answer: {getattr(e, 'reason', e)}") from e
        raise Unavailable(f"The language model stopped: {server.last_words()}") from e
    if not isinstance(content, str):
        raise RuntimeError("The language model returned no text")
    return content.strip()


def _reason(e: urllib.error.HTTPError) -> str:
    try:
        return json.load(e)["error"]["message"]
    except (ValueError, KeyError, TypeError, OSError):
        return f"HTTP {e.code}"
