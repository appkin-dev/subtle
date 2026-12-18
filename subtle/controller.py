"""The app behind the window: settings, models, the running meeting, history.

The UI calls `api_*` methods (through server.py) and listens to `emit`ted
events; everything here is safe to call from any thread.
"""

from __future__ import annotations

import os
import platform
import re
import shutil
import sys
import threading
import time
import urllib.parse
import webbrowser
from functools import partial
from pathlib import Path

from . import replies
from . import (asr, cloud, dictation, harness, languages, llm, mcp, models as catalog, notes, rules, store, system,
               translate, writing)
from .pipeline import LiveSession
from .record import Recorder, markdown
from .settings import Settings

QUIET_S = 300     # the others not heard this long: is the call over?
ASK_EVERY_S = 60  # ...asked again this often: the pill may have gone unseen
ANSWER_S = 300    # nobody says it is not: the recording stops this long after the question
AUTO_NOTES_S = 60  # a shorter recording gets notes only when asked: a call started again, a test
KEEP_LINES = 400  # transcript lines the UI can re-read after a reload


class UnknownAction(Exception):
    pass


class Controller:
    def __init__(self, backend: str = "auto"):
        self.backend = backend
        self.settings = Settings()
        self.listeners: list = []          # callables taking an event dict
        self.lock = threading.RLock()
        # The speech models, each loaded when first used and freed after `unload_after_min`.
        self.models = asr.Models(self.settings["final_model"], backend, self._models_changed)
        self.fetching = 0                  # _fetch runs, waiting or downloading: the speech models come first
        self.fetch_lock = threading.Lock()  # one _fetch downloads at a time
        self.downloading = None            # "Downloading … 40%" while the speech models download
        self.download_error = None         # why they could not be
        self.switch_pending = False        # a final model picked while the models were busy
        self.translator = "idle"           # idle | loading | ready | why it is unavailable
        self.downloads: dict[str, float] = {}
        self.session: LiveSession | None = None
        self.translating = False           # the running meeting has a translator
        self.translation_failed = False    # its last line came back with an error
        self.starting = False
        self.stopping = False              # a meeting is saving its last stretches
        self.session_started = 0.0
        self.stops_at: float | None = None  # the call looks over: when its recording stops (time.time)...
        self.ask_at = 0.0                   # ...and when to ask again whether it is over
        self.lines: list[dict] = []
        self.reply_changed = threading.Condition(self.lock)
        self.reply_turn: tuple[str, float] | None = None  # session and earliest time to check this turn
        self.reply_epoch = 0  # invalidates in-flight summaries on clear, stop and settings changes
        self.reply_deadline = 0.0
        self.reply_job: threading.Thread | None = None
        self.reply: dict | None = None
        self.partials: dict[int, str] = {}
        self.devices: list = []
        self.device_error = None
        self.default_speakers = self.default_mic = None
        self.hotkeys_paused = False        # the UI is recording a new hotkey
        self.window = None                 # set by window.py
        self.pick_file = None              # set by window.py: native file dialog
        self.dictation = None              # set by hotkeys.py
        self.writing = False               # a draft is being rewritten
        self.show_window = lambda: None    # set by window.py
        self.set_autostart = system.set_autostart  # the shell starts itself with the computer instead
        self.check_updates = None          # set in the installed app: asks its shell to check now
        self.update: dict | None = None    # the shell's updater, as it last said (None: no shell)
        self.file_job: threading.Thread | None = None
        self.notes_queue: list[str] = []   # sessions waiting for notes, the first being written
        self.notes_job: threading.Thread | None = None
        self.closing = False               # quitting: no new notes, the language model goes
        self.unload_timer: threading.Timer | None = None
        self._use_llm()                    # the local model, an API the user holds a key for, or none yet

    # ---- plumbing ----------------------------------------------------------

    def emit(self, type_: str, **data) -> None:
        event = {"type": type_, **data}
        for listener in list(self.listeners):
            listener(event)

    def call(self, name: str, args: dict):
        method = getattr(self, f"api_{name}", None)
        if method is None:
            raise UnknownAction(name)
        return method(**args)

    def boot(self) -> None:
        """Background start-up: devices, models, then the translator."""
        store.import_folders(self.sessions_dir())  # folders recorded before the store; quick when none
        self.refresh_devices()
        threading.Thread(target=self._fetch, daemon=True).start()

    def busy(self) -> bool:
        """Something runs that an update must not cut short (a download, which would go on
        from where it stopped, but only once the updated app is started again)."""
        with self.lock:
            downloading = bool(self.downloads)
        return downloading or self._busy()

    def _busy(self) -> bool:
        """Something is using the models right now."""
        with self.lock:
            return bool(self.session or self.starting or self.stopping or self.notes_queue or self.reply_job
                        or (self.file_job and self.file_job.is_alive())
                        or self.writing
                        or (self.dictation is not None and (self.dictation.busy or self.dictation.listening)))

    def after_use(self) -> None:
        """A meeting, file or dictation finished: apply what waited for that."""
        with self.lock:
            switch = self.switch_pending and not self._busy()
        if switch:
            self._switch_final()
        self._schedule_unload()

    # ---- models --------------------------------------------------------------

    def _fetch(self) -> None:
        """Download what is missing (the first run, a new final model), with progress:
        the final model first, which is all a dictation needs, then the meeting's.
        Nothing is loaded: each model loads when first used. One run at a time (a new
        final model waits for the first run); after the last, the language model's
        files, if it is the local one, again without starting it."""
        with self.lock:
            self.fetching += 1
        try:
            with self.fetch_lock:
                self._fetch_speech()
        finally:
            with self.lock:
                self.fetching -= 1
                last = not self.fetching
        if last and llm.local() and not llm.downloaded():  # an API needs none of it, and none chosen nothing
            self._fetch_llm()

    def _fetch_speech(self) -> None:
        fetched = set()

        def progress(spec, done, total):
            share = done / max(total, 1)
            with self.lock:
                label = f"Downloading {spec.name}… {int(share * 100)}%"
                if label == self.downloading and done != total:
                    return
                self.downloading = label
                self.downloads[spec.id] = share
                fetched.add(spec.id)
            self.emit("download", id=spec.id, progress=share)
            self.emit("status", **self.status())

        error = None
        try:
            for model_id in (self.settings["final_model"], catalog.VAD, catalog.LIVE, catalog.DIAR):
                spec = catalog.BY_ID[model_id]
                catalog.ensure(spec, lambda done, total, spec=spec: progress(spec, done, total))
        except Exception as e:
            error = str(e)
        with self.lock:
            self.downloading, self.download_error = None, error
            for model_id in fetched:  # other downloads (Models page, translator) go on
                self.downloads.pop(model_id, None)
        for model_id in fetched:
            self.emit("download", id=model_id, progress=None)
        self.emit("models", models=self.model_list())
        self.emit("status", **self.status())

    def speech_wait(self) -> str | None:
        """Why a dictation cannot start yet: its speech model is still downloading (how
        far). A download that failed is tried again now. None once the model is here."""
        spec = catalog.BY_ID[self.models.final_id]
        if catalog.downloaded(spec):
            return None
        with self.lock:
            share, error, retry = self.downloads.get(spec.id), self.download_error, not self.fetching
        if retry:  # the first start's download failed (offline): the press tries again
            threading.Thread(target=self._fetch, daemon=True).start()
            return f"{spec.name} could not be downloaded ({error}): trying again" if error else \
                f"Downloading {spec.name}…: dictation works once it is here"
        far = f" {int(share * 100)}%" if share is not None else ""
        return f"Downloading {spec.name}…{far}: dictation works once it is here"

    def _fetch_llm(self) -> None:
        """The language model's files; its state stays as it is (a start may come meanwhile)."""
        fetched = {llm.MODEL.id}

        def progress(spec, done, total):
            with self.lock:
                self.downloads[spec.id] = done / max(total, 1)
                fetched.add(spec.id)  # the runtime too
            self.emit("download", id=spec.id, progress=done / max(total, 1))

        try:
            llm.download(progress)
        except Exception as e:
            with self.lock:
                if self.translator == "idle":
                    self.translator = str(e)
        with self.lock:
            for model_id in fetched:
                self.downloads.pop(model_id, None)
        for model_id in fetched:
            self.emit("download", id=model_id, progress=None)
        self.emit("models", models=self.model_list())
        self.emit("status", **self.status())

    def _models_changed(self) -> None:
        """A speech model started or finished loading (or was freed)."""
        self.emit("status", **self.status())

    def _switch_final(self) -> None:
        """Use the final model the settings name, once nothing is using the models."""
        with self.lock:
            if self.models.final_id == self.settings["final_model"]:
                self.switch_pending = False
                return
            if self._busy():
                self.switch_pending = True
                return
            self.switch_pending = False
            old = self.models
            self.models = asr.Models(self.settings["final_model"], self.backend, self._models_changed)
        old.close()
        threading.Thread(target=self._fetch, daemon=True).start()  # if it is not downloaded yet

    def _schedule_unload(self) -> None:
        """Free the memory after `unload_after_min` with nothing running."""
        with self.lock:
            if self.unload_timer:
                self.unload_timer.cancel()
            minutes = self.settings["unload_after_min"]
            if not minutes or not (self.models.loaded() or llm.running()):
                self.unload_timer = None
                return
            self.unload_timer = threading.Timer(minutes * 60, self._unload)
            self.unload_timer.daemon = True
            self.unload_timer.start()

    def _unload(self) -> None:
        if self._busy() or not self.models.close(unless=self._busy):
            self._schedule_unload()  # in use: try again later
            return
        with self.lock:
            self.translator = "idle"
        llm.stop()  # the language model goes with them
        self.emit("status", **self.status())

    def _prepare_translator(self) -> None:
        """Start the language model, downloading it on first use."""
        if llm.running():
            return
        with self.lock:
            self.translator = "loading"
        self.emit("status", **self.status())
        fetched = set()

        def progress(spec, done, total):
            share = done / max(total, 1)
            with self.lock:
                self.downloads[spec.id] = share
                fetched.add(spec.id)
            self.emit("download", id=spec.id, progress=share)

        try:
            llm.start(progress)
            state = "ready"
        except llm.Unavailable:
            state = None  # stopped meanwhile by an unload or a retry, which set the state
        except Exception as e:
            state = str(e)
        with self.lock:
            for model_id in fetched:
                self.downloads.pop(model_id, None)
            if state:
                self.translator = state
            session = self.session
            tr = session.translator if state not in (None, "ready") and session else None
            if tr:  # carry on without translation
                session.translator, self.translating = None, False
        if tr:
            tr.close()
        for model_id in fetched:
            self.emit("download", id=model_id, progress=None)
        if fetched:
            self.emit("models", models=self.model_list())
        self.emit("status", **self.status())
        if state == "ready" and (why := llm.on_cpu()) and why != llm.INTEGRATED:
            self.emit("error", message=f"The translator runs on the CPU, slower: the GPU could not load it ({why})")

    def status(self) -> dict:
        translator = self.translator
        api = llm.remote()
        if not llm.chosen():
            translator = "none"
        elif isinstance(api, harness.Harness) and harness.looked() is None and not api.problem():
            translator = "loading"  # looking for it
        elif api is not None:  # nothing to load: it answers, or says why not
            translator = api.problem() or llm.failure() or "ready"
        elif translator == "ready" and not llm.running():  # the server died under us
            translator = "error: the language model stopped, press Retry"
        cpu = llm.on_cpu()
        with self.lock:
            loading = self.models.loading()
            if self.downloading or loading:
                models = "loading"
            elif error := self.download_error or self.models.error:
                models = f"error: {error}"
            else:
                models = "ready" if self.models.loaded() else "idle"
            return {
                "models": models,
                "backend": self.models.backend,
                "loading": self.downloading or (f"Loading {', '.join(loading)}…" if loading else None),
                "translator": translator,
                # running, but on the CPU, and why: slower
                "translator_cpu": cpu if cpu in (None, llm.INTEGRATED) else "the GPU could not load it",
                "llm": llm.name(),
                "llm_api": api.name if api else None,  # the provider, when an API answers
                "recording": self.session is not None or self.stopping,
                "stopping": self.stopping,
                "started": self.session_started if self.session else None,
                "stops_at": self.stops_at,
            }

    # ---- devices -------------------------------------------------------------

    def refresh_devices(self) -> None:
        try:
            from .audio import list_devices
            found, speakers, mic = list_devices()
            self.device_error = None
        except Exception as e:
            self.device_error = str(e)
            found, speakers, mic = [], None, None
        with self.lock:
            self.devices = found
            self.default_speakers = next((d.label for d in found if d.index == speakers), None)
            self.default_mic = next((d.label for d in found if d.index == mic), None)
        self.emit("devices", **self.device_state())

    def device_state(self) -> dict:
        with self.lock:
            return {
                "meeting": [d.label for d in self.devices],
                "mics": [d.label for d in self.devices if not d.loopback],
                "default_meeting": self.default_speakers,
                "default_mic": self.default_mic,
            }

    def _resolve(self, label, default, what: str):
        """The device by its saved label, else the default (saying so). Devices are
        listed afresh first: a headset may have connected since."""
        with self.lock:
            found = next((d for d in self.devices if d.label == label), None) if label else None
            fallback = next((d for d in self.devices if d.label == default), None)
        if label and found is None and fallback is not None:
            self.emit("error", message=f"{what} “{label}” is not connected; using {fallback.label}")
        return found or fallback

    def dictation_mic(self):
        self.refresh_devices()
        label = self.settings["mic_device"]
        return self._resolve(None if label == "off" else label, self.default_mic, "Microphone")

    def prepare_dictation(self) -> None:
        """The dictation hotkey went down: load what it will need while the user speaks."""
        try:
            self.models.final
        except Exception:
            return  # the release tries again and reports it
        if self.dictation is not None and self.dictation.to_draft:
            return  # The editor only needs speech recognition until Rewrite.
        if self.settings["dictation_style"] != "exact" or self.settings["dictation_target"]:
            self.prepare_llm()

    def prepare_llm(self) -> None:
        """Start the language model and wait until it runs (or failed), unless it
        must be downloaded first (that goes on in the background) or its last start
        failed: Retry in Settings tries again, not every dictation."""
        with self.lock:
            if self.translator not in ("idle", "loading", "ready") or not llm.chosen():
                return
        if llm.downloaded():
            self._prepare_translator()
        else:
            threading.Thread(target=self._prepare_translator, daemon=True).start()

    def models_for_use(self) -> asr.Models:
        """The models, which load as they are used; `after_use` when done."""
        with self.lock:
            if self.unload_timer:
                self.unload_timer.cancel()
            return self.models

    # ---- meeting -------------------------------------------------------------

    def toggle_meeting(self) -> None:
        try:
            if self.status()["recording"]:
                self.api_stop()
            else:
                self.api_start()
        except Exception as e:
            self.emit("error", message=str(e))

    def api_start(self) -> dict:
        with self.lock:
            if self.closing:  # quitting: shutdown() checked for a starting meeting already
                raise RuntimeError("Subtle is quitting")
            if self.session or self.starting:
                return self.status()
            if self.stopping:
                raise RuntimeError("Still saving the previous meeting — try again in a moment")
            self.starting = True
            if self.unload_timer:
                self.unload_timer.cancel()
        try:
            return self._start()
        finally:
            with self.lock:
                self.starting = False

    def _start(self) -> dict:
        models = self.models_for_use()  # loaded by the session's threads: its audio waits for them
        self.refresh_devices()
        s = self.settings.snapshot()
        s["target_language"] = self._target(s["target_language"], "This meeting")
        speakers = self._resolve(s["meeting_device"], self.default_speakers, "Meeting audio")
        if speakers is None:
            raise RuntimeError(self.device_error or "No meeting audio device")
        mic = None
        if s["mic_device"] != "off":
            mic = self._resolve(s["mic_device"], self.default_mic, "Microphone")
        mic = mic if mic != speakers else None

        from .audio import DeviceCapture, Mixer

        def capture(device, feed):
            return DeviceCapture(device, feed, lambda message: self.emit("error", message=message))

        def make_source(feed):
            if mic is None:
                return capture(speakers, feed)
            return Mixer(lambda f: capture(speakers, f), lambda f: capture(mic, f), feed,
                         lambda: self.emit("error", message=f"No sound from {mic.label}: it is muted, "
                                           "so your voice is not transcribed. Unmute it or pick another mic."))

        started = time.strftime("%Y-%m-%d %H:%M:%S")
        recorder = Recorder(self._new_folder(), [
            f"Subtle meeting {started}",
            f"Meeting audio: {speakers.label} · My mic: {mic.label if mic else 'off'}",
            f"Speech: {languages.name(languages.spoken(s['speech_language'], s['preferred_languages'])) or 'auto'} · "
            f"Translate to: {languages.name(s['target_language']) or 'off'} · "
            f"Final pass: {catalog.BY_ID[models.final_id].name}",
            "audio.wav: 16 kHz mono, as the recognizer heard it; times are positions in it",
        ])
        loaded = threading.Event()

        def load():  # the speech models first, so they get the GPU's memory before the language model
            try:
                models.live, models.vad, models.final, models.diar
            except Exception:
                pass  # the session's threads say so
            try:
                if s["target_language"] or ((s["live_summary"] or s["reply_enabled"]) and llm.chosen()):
                    self._prepare_translator()
            finally:
                loaded.set()

        try:
            session = LiveSession(models, make_source, s["speech_language"], s["target_language"],
                                  partial(self._on_session_event, recorder.id), recorder, s["vocabulary"],
                                  lambda: self.settings["replacements"], loaded.wait, s["preferred_languages"])
            session.start()
        except Exception:
            recorder.discard()
            raise
        with self.lock:
            self.session, self.session_started, self.stops_at = session, time.time(), None
            self.translating = session.translator is not None
            self.partials.clear()
        threading.Thread(target=load, daemon=True).start()
        threading.Thread(target=self._watch_call, args=(session,), name="call", daemon=True).start()
        self.emit("session", started=True, id=recorder.id, folder=str(recorder.folder))
        self.emit("status", **self.status())
        return self.status()

    def api_stop(self) -> dict:
        with self.lock:
            session, self.session = self.session, None
            if session is None:
                return self.status()
            self.stopping, self.stops_at = True, None
            recap = (self.reply or {}).get("summary")
            self._cancel_reply()
        self.emit("status", **self.status())
        try:
            session.stop()
        finally:
            with self.lock:
                self.stopping = False
                self.partials.clear()
        self.emit("session", started=False, id=session.recorder.id, folder=str(session.recorder.folder), recap=recap)
        # Live preview and speakers only serve meetings (speakers files too): freed now,
        # the rest after `unload_after_min`.
        self.models.close("live", "diar", unless=lambda: bool(
            self.session or self.starting or (self.file_job and self.file_job.is_alive())))
        self._apply_retention()
        self._auto_notes(session.recorder.id)
        self.after_use()
        self.emit("status", **self.status())
        return self.status()

    # A call that ends leaves the mic recording the room until someone thinks of Stop.

    def _watch_call(self, session) -> None:
        while not self.closing:
            time.sleep(5)
            if self.session is not session:
                return
            self._check_call(session)

    def _check_call(self, session) -> None:
        """Asks whether the call is over once the others have been silent for QUIET_S,
        every ASK_EVERY_S from then on, and stops the recording ANSWER_S later, unless
        they speak or the user keeps it."""
        now = time.time()
        with self.lock:
            if self.session is not session:
                return
            was, last = self.stops_at, session.others_last()
            if last is None or time.monotonic() - last < QUIET_S:
                self.stops_at = None
            elif was is None:
                self.stops_at, self.ask_at = now + ANSWER_S, now
            changed = self.stops_at != was
            over = self.stops_at is not None and now >= self.stops_at
            ask = self.stops_at is not None and not over and now >= self.ask_at
            if ask:
                self.ask_at = now + ASK_EVERY_S
        if over:
            self.api_stop()
        if over or ask:
            self.emit("call_over", stopped=over)
        if changed:
            self.emit("status", **self.status())

    def api_keep_recording(self) -> dict:
        """The call is not over."""
        with self.lock:
            if self.session is not None:
                self.session.others_here()
            self.stops_at = None
        self.emit("status", **self.status())
        return {}

    def _on_session_event(self, session_id: str, kind: str, *a) -> None:
        with self.lock:
            if kind == "partial":
                self.partials[a[0]] = a[1]
                event = {"stretch": a[0], "text": a[1]}
            elif kind == "final":
                self.partials.pop(a[0], None)
                event = {"stretch": a[0]}
            elif kind == "sentence":
                line = {"id": a[0], "session": session_id, "text": a[1], "lang": a[2], "speaker": None,
                        "translation": "" if self.translating else None,
                        "at": time.time() - self.session_started}
                self.lines.append(line)
                del self.lines[:-KEEP_LINES]
                event = dict(line)
            elif kind == "translation":
                event = {"id": a[0], "text": a[1], "error": a[2]}
                self._patch_line(a[0], translation=a[1])
            elif kind == "speaker":
                event = {"id": a[0], "speaker": a[1]}
                self._patch_line(a[0], speaker=a[1])
            else:
                event = {"message": a[0]}
        self.emit(kind, **event)
        if kind == "sentence" or (kind == "speaker" and a[1] == "me"):
            self._reply_changed(session_id)
        if kind == "translation" and (a[2] or self.translation_failed):
            self.translation_failed = bool(a[2])
            self.emit("status", **self.status())  # show that translation is down (or back), not just this line

    def _patch_line(self, line_id: int, **fields) -> None:
        for line in reversed(self.lines):
            if line["id"] == line_id:
                line.update(fields)
                return

    def api_clear(self) -> dict:
        with self.lock:
            self.lines.clear()
            self._cancel_reply()
        return {}

    # ---- suggestions during a call ---------------------------------------------

    def _cancel_reply(self) -> None:
        """Under self.lock. Also invalidate a request that has already reached the model."""
        self.reply_epoch += 1
        self.reply_deadline = 0.0
        self.reply_turn = None
        self.reply_changed.notify_all()
        if self.reply is not None:
            self.reply = None
            self.emit("reply", result=None)

    def _reply_changed(self, session_id: str) -> None:
        """One worker at most. A burst of sentences replaces the pending turn.
        The microphone's 'me' label follows its sentence immediately (LiveSession._emit)."""
        with self.reply_changed:
            if not self.session or self.session.recorder.id != session_id or self.closing:
                return
            if not (self.settings["live_summary"] or self.settings["reply_enabled"]) or not llm.chosen():
                return
            if not self.lines or self.lines[-1]["session"] != session_id:
                return
            if self.reply and (self.reply.get("requests") or self.reply.get("error")):
                # Retire stale drafts, keeping the last good recap until its replacement arrives.
                summary = self.reply.get("summary")
                self.reply = {"summary": summary, "requests": []} if summary else None
                self.emit("reply", result=self.reply)
            now = time.monotonic()
            if not self.reply_deadline:
                self.reply_deadline = now + replies.MAX_WAIT
            self.reply_turn = (session_id, min(now + replies.PAUSE, self.reply_deadline))
            self.reply_changed.notify_all()
            if self.reply_job is None:
                self.reply_job = threading.Thread(target=self._reply_worker, name="replies", daemon=True)
                self.reply_job.start()

    def _reply_worker(self) -> None:
        while True:
            with self.reply_changed:
                turn = self.reply_turn
                if turn is None or self.closing or self.session is None:
                    self.reply_job = None
                    break
                session, deadline = turn
                if (delay := deadline - time.monotonic()) > 0:
                    self.reply_changed.wait(delay)
                    continue
                self.reply_deadline = 0.0
                epoch = self.reply_epoch
                lines = [dict(line) for line in self.lines[-replies.CONTEXT:] if line["session"] == session]
                read = self.settings["reply_translation"] or self.session.target or "ru"
                write = self.settings["reply_language"]
                summarize, suggest = self.settings["live_summary"], self.settings["reply_enabled"]
                previous = (self.reply or {}).get("summary", "")
            try:
                if not llm.running() and self.translator == "idle":
                    self._prepare_translator()
                with self.lock:
                    if turn is not self.reply_turn or self.closing:
                        continue
                    if not llm.running() and self.translator not in ("loading", "ready"):
                        raise RuntimeError(f"The language model is not available: {self.translator}")
                result = replies.live(lines, read, write, previous=previous, suggest=suggest, summarize=summarize)
            except Exception as e:
                result = {"error": str(e), "requests": []}
            with self.lock:
                if epoch != self.reply_epoch or self.closing:
                    continue
                if turn is not self.reply_turn:
                    # A newer line is waiting. The completed recap is still useful during long turns.
                    if not summarize or not result.get("summary"):
                        continue
                    result = {"summary": result["summary"], "requests": []}
                else:
                    self.reply_turn = None
                if summarize and not result.get("summary"):
                    result["summary"] = previous
                self.reply = result if result.get("summary") or result["requests"] or result.get("error") else None
                self.emit("reply", result=self.reply)
        if not self.session:
            self.after_use()

    # ---- state, settings ------------------------------------------------------

    def api_state(self) -> dict:
        with self.lock:
            lines, partials = list(self.lines), dict(self.partials)
        return {
            "settings": self.public_settings(),
            "status": self.status(),
            "devices": self.device_state(),
            "models": self.model_list(),
            "languages": {"speech": languages.SPEECH, "target": languages.TARGET},
            "llm_providers": [{"id": k, "name": p.name, "url": p.url, "model": p.model}
                              for k, p in cloud.PROVIDERS.items()],
            "harnesses": [{"id": k, "name": h.name, "plan": h.plan, "company": h.company, "models": h.models,
                           "model": h.model, "sign_in": h.sign_in} for k, h in harness.HARNESSES.items()],
            "lines": lines,
            "reply": self.reply,
            "partials": partials,
            "sessions": self.session_list(),
            "dictations": self.api_dictations(),
            "update": self.update,
            "platform": sys.platform,
            "needs_llama_server": sys.platform.startswith("linux") and not llm.server_installed(),
            "claude": mcp.setup(),  # Settings › Claude
            # The welcome: what to suggest translating into, and whether Gemma would have a GPU.
            "suggested_target": languages.suggest_target(system.preferred_languages()),
            "gpu": dict(zip(("name", "memory"), system.gpu() or ())) or None,
            "legal": legal_dir() is not None,  # Settings › About can open the licences
        }

    def public_settings(self) -> dict:
        """The settings as the window sees them: with what it may show of the API keys."""
        return {**self.settings.snapshot(), "llm_keys": cloud.hints()}

    def api_settings(self, changes: dict) -> dict:
        writing.validate(changes)
        changed = self.settings.update(changes)
        reset_live = changed.keys() & {"live_summary", "reply_enabled", "reply_language", "reply_translation",
                                      "llm_provider", "llm_models", "llm_url"}
        if reset_live:
            with self.lock:
                self._cancel_reply()
        if changed.keys() & {"llm_provider", "llm_models", "llm_url"}:
            self._switch_llm()
        if reset_live:
            with self.lock:
                # Only recheck actual speech. A meeting can still be waiting for its first line.
                if self.session and self.lines:
                    self._reply_changed(self.lines[-1]["session"])
        if "preferred_languages" in changed and (session := self.session):
            session.asr.preferred = changed["preferred_languages"]  # from the next stretch of speech on
        if "speech_language" in changed and (session := self.session):
            session.asr.language = changed["speech_language"]  # from the next stretch of speech on
        if "final_model" in changed:
            self._switch_final()
        if "unload_after_min" in changed:
            self._schedule_unload()
        if "on_top" in changed and self.window:
            self.window.on_top = bool(changed["on_top"])
        if "autostart" in changed:
            self.set_autostart(bool(changed["autostart"]))
        self.emit("settings", **self.public_settings())
        return self.public_settings()

    # ---- the language model: on this computer, an API, or an agent CLI --------------

    def _use_llm(self) -> cloud.Provider | harness.Harness | None:
        """Tell llm what the settings choose: an API, a CLI, the local model, or none ("none")."""
        s = self.settings.snapshot()
        chosen = (cloud.provider(s["llm_provider"], s["llm_models"], s["llm_url"])
                  or harness.provider(s["llm_provider"], s["llm_models"]))
        llm.use(chosen, local=s["llm_provider"] == "local")
        if isinstance(chosen, harness.Harness) and harness.looked() is None:  # found before the first request
            threading.Thread(target=self.api_harnesses, daemon=True).start()
        return chosen

    def api_harnesses(self, again: bool = False) -> dict:
        """The agent CLIs installed and where (this computer, WSL), signed in or not:
        looked for once (WSL may need to start), again on asking."""
        found = harness.detect(again)
        self.emit("status", **self.status())  # a chosen one found, or not, says so
        return {k: {"where": f.where, "path": f.path, "version": f.version, "signed_in": f.signed_in}
                for k, f in found.items()}

    def _switch_llm(self) -> None:
        """Use what the settings choose now. On the local model again (or at last), it
        is fetched (if missing; after the speech models if they are still coming) and
        started for a meeting that translates; until it runs, that meeting's lines say
        why they are not translated."""
        was_local = llm.local()
        chosen = self._use_llm()
        if chosen is not None:
            with self.lock:  # a meeting whose translation the local model dropped is translated again
                if self.session is not None and self.session.translate():
                    self.translating = True
        elif llm.local() and not was_local:
            with self.lock:
                self.translator = "idle"
                translating, fetching = self.translating, self.fetching
            if translating:
                threading.Thread(target=self._prepare_translator, daemon=True).start()
            elif not llm.downloaded() and not fetching:  # else _fetch gets it once the speech models are here
                threading.Thread(target=self._fetch_llm, daemon=True).start()
        elif not llm.chosen():
            with self.lock:
                self.translator = "idle"
        self.emit("status", **self.status())

    def _target(self, target: str | None, what: str) -> str | None:
        """The language a meeting or file is translated into: none without a language model, saying so."""
        if target and not llm.chosen():
            self.emit("error", message=f"{what} is not translated: {llm.NOT_CHOSEN}")
            return None
        return target

    def api_llm_key(self, provider: str, key: str | None) -> dict:
        """Keep (or, empty, forget) the API key for `provider`. It is never sent back."""
        cloud.set_key(provider, key)
        self._switch_llm()
        self.emit("settings", **self.public_settings())
        return self.public_settings()

    def api_llm_test(self) -> dict:
        """Try the chosen API: the models its key can use (to pick one from), and one
        short translation, timed. A CLI: looked for again, then the translation.
        `error`: why it would not answer."""
        api = llm.remote()
        if api is None:
            raise RuntimeError("Choose an API first")
        result = {"models": [], "reply": None, "seconds": None, "error": None}
        if isinstance(api, harness.Harness):
            harness.detect(again=True)  # installed or signed in since
            result["models"] = list(api.spec.models)
            if why := api.problem():
                self.emit("status", **self.status())
                return {**result, "error": why}
        elif not api.url or not (api.key or api.id == "custom"):
            return {**result, "error": api.problem()}  # nothing to try with
        else:
            try:
                result["models"] = cloud.models(api)
            except Exception as e:  # a server may list none: the translation below tells
                result["error"] = str(e)
            if not api.model:
                return {**result, "error": result["error"] or api.problem()}
        start = time.monotonic()
        try:
            result["reply"] = translate.translate("Good morning, everyone. Shall we start?", "en-US", "de", timeout=60)
            result.update(seconds=round(time.monotonic() - start, 2), error=None)
        except Exception as e:
            result["error"] = str(e)
        self.emit("status", **self.status())  # it answers now, or why not
        return result

    def api_retry_translator(self) -> dict:
        def restart():
            llm.stop()
            with self.lock:
                if self.unload_timer:
                    self.unload_timer.cancel()
            try:
                self._prepare_translator()
            finally:
                self.after_use()  # freed again after `unload_after_min` unused

        threading.Thread(target=restart, daemon=True).start()
        return {}

    def api_devices(self) -> dict:
        self.refresh_devices()
        return self.device_state()

    def api_hotkeys_pause(self, paused: bool) -> dict:
        self.hotkeys_paused = bool(paused)
        return {}

    def api_dictate(self, action: str) -> dict:
        """Explicit dictation controls for desktops without a global keyboard hook."""
        if not sys.platform.startswith("linux") or self.dictation is None:
            raise RuntimeError("Use the Ubuntu desktop window for dictation")
        if action == "start":
            self.dictation.press()
        elif action == "start_draft":
            self.dictation.press(to_draft=True)
        elif action == "finish":
            self.dictation.release()
        elif action == "cancel":
            self.dictation.cancel()
        else:
            raise ValueError("Unknown dictation action")
        return {}

    # ---- models list, downloads ----------------------------------------------

    def model_list(self) -> list[dict]:
        with self.lock:
            downloads = dict(self.downloads)
        return [{
            "id": s.id, "name": s.name, "role": s.role, "about": s.about, "ru": s.ru, "en": s.en,
            "speed": s.speed, "size": s.size, "downloaded": catalog.downloaded(s),
            "progress": downloads.get(s.id),
        } for s in catalog.CATALOG if s.role in ("live", "final", "llm")]

    def api_download(self, model_id: str) -> dict:
        spec = catalog.BY_ID[model_id]

        def run():
            def progress(done, total):
                with self.lock:
                    self.downloads[model_id] = done / max(total, 1)
                self.emit("download", id=model_id, progress=done / max(total, 1))
            try:
                catalog.ensure(spec, progress)
                error = None
            except Exception as e:
                error = str(e)
            with self.lock:
                self.downloads.pop(model_id, None)
            self.emit("download", id=model_id, progress=None, error=error)
            self.emit("models", models=self.model_list())

        threading.Thread(target=run, daemon=True).start()
        return {}

    def api_delete_model(self, model_id: str) -> dict:
        spec = catalog.BY_ID[model_id]
        with self.lock:
            loaded = self.models.final_id
        if spec.role != "final" or model_id in (self.settings["final_model"], loaded):
            raise RuntimeError("This model is in use")
        catalog.delete(spec)
        self.emit("models", models=self.model_list())
        return {}

    # ---- history -------------------------------------------------------------

    @staticmethod
    def sessions_dir() -> Path:
        return catalog.data_dir() / "sessions"

    def _new_folder(self, suffix: str = "") -> Path:
        base = self.sessions_dir() / (time.strftime("%Y-%m-%d_%H-%M-%S") + suffix)
        folder, n = base, 2
        while folder.exists():
            folder, n = base.with_name(f"{base.name}-{n}"), n + 1
        return folder

    def session_list(self) -> list[dict]:
        return [{"name": s["id"], "path": s["folder"], "minutes": s["minutes"], "preview": s["preview"],
                 "kind": s["kind"], "title": s["title"], "hidden": s["hidden"]} for s in store.list_sessions(200)]

    def set_update(self, state: dict) -> None:
        with self.lock:
            self.update = state
        self.emit("update", **state)

    def api_check_updates(self) -> dict:
        if self.check_updates is None:
            raise RuntimeError("Updates come with the installed app")
        self.check_updates()
        return {}

    def api_dictate_to_draft(self, capture_id: int) -> bool:
        return self.dictation is not None and self.dictation.route_to_draft(capture_id)

    def api_rewrite(self, text: str) -> dict:
        """One draft, returned only to the requesting window."""
        if not text.strip():
            raise ValueError("Enter some text first")
        if len(text) > writing.MAX_TEXT:
            raise ValueError(f"Work with up to {writing.MAX_TEXT:,} characters at a time")
        settings = self.settings.snapshot()
        if settings["dictation_style"] == "exact" and not settings["dictation_target"]:
            return {"text": text}
        if not llm.chosen():
            raise RuntimeError(llm.NOT_CHOSEN)
        with self.lock:
            if self.writing or self.closing:
                raise RuntimeError("The editor is busy")
            self.writing = True
        try:
            self.models_for_use()
            if not llm.running():
                self._prepare_translator()
                if not llm.running():
                    raise RuntimeError(f"The language model is not available: {self.translator}")
            return {"text": writing.rewrite(text, settings)}
        finally:
            with self.lock:
                self.writing = False
            self.after_use()

    def api_dictations(self) -> list[dict]:
        return [{**d, "summary": dictation.summary(d["timings"])} for d in store.list_dictations()]

    def api_clear_dictations(self) -> list[dict]:
        dictation.clear_history()
        return []

    def api_sessions(self) -> list[dict]:
        return self.session_list()

    def api_search(self, query: str) -> list[dict]:
        return store.search(query, 100)

    def api_session(self, session: str) -> dict:
        """One session for its own view: the row with its notes, and its sentences as Feed lines."""
        s = store.get_session(session)
        if s is None:
            raise LookupError("This recording is gone")
        sentences = s.pop("sentences")
        if s["duration_s"] is None:  # still running, or cut short by a crash
            s["duration_s"] = max((x["end_s"] for x in sentences), default=0)
        s["lines"] = [{"id": x["sid"], "at": x["start_s"], "lang": x["lang"], "text": x["text"],
                       "translation": x["translation"],  # None: shown alone, as in a live meeting without one
                       "speaker": int(x["speaker"]) if (x["speaker"] or "").isdigit() else x["speaker"]}
                      for x in sentences]
        return s

    def api_set_hidden(self, session: str, hidden: bool) -> dict:
        """Hidden sessions stay out of Claude's reach (subtle/mcp.py)."""
        store.set_hidden(session, hidden)
        self.emit("sessions", sessions=self.session_list())
        return {"hidden": bool(hidden)}

    def api_add_to_claude_desktop(self) -> dict:
        return mcp.add_to_desktop()

    def api_open_sessions(self) -> dict:
        folder = self.sessions_dir()
        folder.mkdir(parents=True, exist_ok=True)
        if sys.platform == "win32":
            os.startfile(folder)
        elif sys.platform.startswith("linux"):
            system.open_folder(folder)
        return {"path": str(folder)}

    def api_open(self, path: str) -> dict:
        target = Path(path).resolve()
        if self.sessions_dir().resolve() not in (target, *target.parents):
            raise PermissionError("Only recordings can be opened")
        if sys.platform == "win32":
            os.startfile(target)
        elif sys.platform.startswith("linux"):
            system.open_folder(target)
        return {}

    def api_delete_session(self, path: str) -> dict:
        target = Path(path).resolve()
        if target.parent != self.sessions_dir().resolve():
            raise PermissionError("Only recordings can be deleted")
        self._remove(target.name)
        self.emit("sessions", sessions=self.session_list())
        return {}

    def _apply_retention(self) -> None:
        if keep := self.settings["keep_sessions"]:
            for old in store.list_sessions()[keep:]:
                try:
                    self._remove(old["id"])
                except OSError:
                    pass  # a file in it is open: the next session retries
        self.emit("sessions", sessions=self.session_list())

    def _remove(self, session_id: str) -> None:
        """The folder first: if Windows keeps a file in it open, the session stays listed
        whole instead of coming back half-deleted with the next start's import.
        A session still being recorded is refused the same way, on any system."""
        if session_id in Recorder.running:
            raise PermissionError("This recording is still running: delete it once it has ended")
        folder = self.sessions_dir() / session_id
        if folder.exists():
            shutil.rmtree(folder)
        store.delete_session(session_id)

    # ---- after-call notes ---------------------------------------------------------

    def api_notes(self, session: str, regenerate: bool = False) -> dict:
        """The session's notes (notes.py) if it has them and `regenerate` is off;
        otherwise they are written in the background: {"state": "working"} now,
        a "notes" event when done."""
        with self.lock:
            if session in self.notes_queue:
                return {"state": "working"}
            recording = {"meeting": bool(self.session or self.starting or self.stopping),
                         "file": bool(self.file_job and self.file_job.is_alive())}
        s = store.get_session(session)
        if s is None:
            raise LookupError("This recording is gone")
        # Unfinished while one of its kind records: that one, most likely (a crash leaves one
        # unfinished too). Its notes come when it ends.
        if s["duration_s"] is None and recording.get(s["kind"]):
            raise RuntimeError("Notes come when the recording ends")
        if s["notes"] and not regenerate:
            return s["notes"]
        if not llm.chosen():
            raise RuntimeError(llm.NOT_CHOSEN)
        if not notes.enough(s["sentences"]) and not (self.settings["reply_enabled"] and s["sentences"]):
            raise RuntimeError("Too little was said for notes")
        self._write_notes(session)
        return {"state": "working"}

    def _auto_notes(self, session: str) -> None:
        """Notes on a meeting or file that just ended, unless it was short or next to nothing was said."""
        s = store.get_session(session)
        if (not self.closing and llm.chosen() and s is not None and s["sentences"]
                and (self.settings["reply_enabled"] or
                     ((s["duration_s"] or 0) >= AUTO_NOTES_S and notes.enough(s["sentences"])))):
            self._write_notes(session)

    def _write_notes(self, session: str) -> None:
        """Queue the session for notes. One is written at a time, so live
        translation always keeps one of the language model's two slots."""
        with self.lock:
            if session in self.notes_queue:
                return
            self.notes_queue.append(session)
            if self.unload_timer:  # the language model must stay up until the queue is done
                self.unload_timer.cancel()
        self.emit("notes", session=session, state="working", notes=None, error=None)
        with self.lock:
            if self.notes_job is None:
                self.notes_job = threading.Thread(target=self._notes_worker, name="notes", daemon=True)
                self.notes_job.start()

    def _notes_worker(self) -> None:
        while True:
            with self.lock:
                if self.closing:  # the language model goes: no relaunching it; api_notes catches up later
                    self.notes_queue.clear()
                if not self.notes_queue:
                    self.notes_job = None  # under the lock: the next _write_notes starts a new worker
                    break
                session = self.notes_queue[0]
            self._notes_for(session)
            with self.lock:
                self.notes_queue.pop(0)
        self.after_use()

    def _notes_for(self, session: str) -> None:
        try:
            s = store.get_session(session)
            if s is None:
                raise LookupError("This recording is gone")
            self.models_for_use()  # no unload while the notes are written
            if not llm.running():  # unloaded while idle, or it failed to start before
                self._prepare_translator()
                if not llm.running():
                    raise RuntimeError(f"The language model is not available: {self.translator}")
            settings = self.settings.snapshot()
            suggest = settings["reply_enabled"]
            target = settings["target_language"]
            if suggest:
                # The recording may have a separate file target or explicitly say "off".
                recorded = _translated_to(s["about"]) if "Translate to:" in s["about"] else target
                target = settings["reply_translation"] or recorded or "ru"
            elif s["kind"] == "file":
                target = _translated_to(s["about"]) or target
            made = notes.generate(s["sentences"], target, include_requests=suggest)
            if suggest and not self.closing and self.settings["reply_enabled"]:
                try:
                    made["replies"] = replies.review(made, s["sentences"], settings["reply_language"])
                except Exception as e:  # losing a suggestion must never lose the actual notes
                    self.emit("error", message=f"Reply suggestions unavailable: {e}")
            store.set_notes(session, made)
        except Exception as e:
            self.emit("notes", session=session, state="error", notes=None, error=str(e))
            return
        self.emit("notes", session=session, state="ready", notes=made, error=None)
        folder = Path(s["folder"])
        if folder.is_dir():  # not recreated if it was deleted meanwhile: the next start would import it
            title = s["about"].split("\n")[0] or session
            try:
                (folder / "notes.md").write_text(notes.markdown(made, title), encoding="utf-8")
            except Exception as e:  # the notes are saved all the same; only their copy beside the audio is missing
                self.emit("error", message=f"notes.md not written: {e}")

    # ---- corrections --------------------------------------------------------------

    def api_edit_sentence(self, session: str, sid: int, text: str) -> dict:
        """The user corrected a line: save it, translate it (again) if its session is
        translated, and propose the rule that would have made the correction (rules.propose).
        Saved unchanged, a line without its translation (it failed, or is still on its way
        in a running session) is translated now. Other views hear of it as an "edited" event."""
        text = " ".join(text.split())
        if not text:
            raise ValueError("A line can't be empty")
        s = store.get_session(session)
        old = next((x for x in s["sentences"] if x["sid"] == sid), None) if s else None
        if old is None:
            raise LookupError("This line is gone")
        changed = text != old["text"]
        if changed:
            store.set_text(session, sid, text)  # from now on a translation of the old text is not kept
        translation, error = old["translation"], None
        target = _translated_to(s["about"])  # None: translation was off, or an older header doesn't say
        if translation is not None:
            target = target or self.settings["target_language"]
        elif target and languages.base(old["lang"]) == languages.base(target):
            target = None  # said in that language: nothing to translate, as in the meeting
        if target and (changed or translation is None):
            try:
                translation = self._translate(text, old["lang"], target)
            except Exception as e:  # the old translation is of the old text: none is better
                translation, error = None, f"Not translated: {e}. To try again, click the line and press Enter"
            store.set_translation(session, sid, translation, text)
        if changed or translation != old["translation"]:
            with self.lock:
                for line in self.lines:
                    if line.get("session") == session and line["id"] == sid:
                        line.update(text=text, translation=translation)
                        if changed:
                            self._reply_changed(session)
            self.emit("edited", session=session, id=sid, text=text, translation=translation)
            self._export(session)
        rule = rules.propose(old["text"], text)
        if rule and rules.apply(rule["from"], self.settings["replacements"]) == rule["to"]:
            rule = None  # a correction does this already
        return {"text": text, "translation": translation, "rule": rule, "error": error}

    def api_add_rule(self, rule: dict) -> dict:
        """Add a correction {"from", "to"}; it replaces one for the same phrase."""
        return self.api_settings({"replacements": rules.add(self.settings["replacements"], rule["from"], rule["to"])})

    def _translate(self, text: str, lang: str | None, target: str) -> str | None:
        """One sentence as the meeting's translator would put it (None: it is in `target`
        already), starting the language model if it was unloaded meanwhile."""
        if not llm.running():  # unloaded while idle, as for notes
            self.models_for_use()
            try:
                self._prepare_translator()
            finally:
                self.after_use()
        result = translate.translate(text, lang, target, terms=self.settings["vocabulary"])
        return None if translate.same(text, result) else result

    def _export(self, session: str) -> None:
        """Write a finished session's transcript.md again (a running one writes it when it ends)."""
        s = store.get_session(session)
        if s and s["duration_s"] is not None and Path(s["folder"]).is_dir():
            text = markdown(s["about"].split("\n"), s["sentences"])
            (Path(s["folder"]) / "transcript.md").write_text(text, encoding="utf-8")

    # ---- files ----------------------------------------------------------------

    def api_pick_file(self):
        if self.pick_file is None:
            raise RuntimeError("Choosing a file needs the Subtle window")
        return self.pick_file()

    def api_transcribe_file(self, path: str) -> dict:
        from .files import transcribe_file

        source = Path(path)
        if not source.is_file():
            raise FileNotFoundError(path)
        with self.lock:
            if self.file_job and self.file_job.is_alive():
                raise RuntimeError("A file is already being transcribed")
            s = self.settings.snapshot()
            target = s["target_language"] if s["file_target"] == "meeting" else s["file_target"]
            target = self._target(target, "This file")
            folder = self._new_folder("_file")

            def run():
                self.emit("file", started=True, name=source.name)
                try:
                    transcribe_file(str(source), self.models_for_use(), s["speech_language"],
                                    target, s["vocabulary"], folder,
                                    lambda kind, **data: self.emit(kind, **data), s["replacements"],
                                    s["preferred_languages"], self._prepare_translator)
                    self.emit("file", done=True, progress=1.0)
                    self._auto_notes(folder.name)
                except Exception as e:
                    self.emit("file", done=True, error=str(e))
                self._apply_retention()
                me = threading.current_thread()  # after_use once this job has ended
                threading.Thread(target=lambda: (me.join(), self.after_use()), daemon=True).start()

            self.file_job = threading.Thread(target=run, name="file", daemon=True)
            self.file_job.start()
        return {}

    # ---- Settings › About --------------------------------------------------------

    def api_feedback(self) -> dict:
        """A new email to the developer in the user's mail app, with what helps answer it."""
        url = feedback_url(self.update.get("current") if self.update else None, [
            "Started from: " + ("the installed app" if getattr(sys, "frozen", False) else "run.cmd"),
            f"Windows: {platform.platform()}" if sys.platform == "win32" else f"System: {platform.platform()}",
            f"Graphics: {gpu[0]}" if (gpu := system.gpu()) else "Graphics: integrated or none",
            f"Speech: {catalog.BY_ID[self.settings['final_model']].name} on {self.models.backend or 'not loaded yet'}",
            f"Language model: {llm.name()}"])
        if sys.platform == "win32":
            os.startfile(url)
        return {"url": url}  # elsewhere the window opens it

    def api_source(self) -> dict:
        """This version's source code on GitHub, in the user's browser: the one URL this opens."""
        url = source_url(self.update.get("current") if self.update else None)
        if sys.platform == "win32":
            os.startfile(url)
        else:
            webbrowser.open(url)  # never the window itself: that would replace Subtle's page
        return {"url": url}

    def api_open_legal(self, name: str) -> dict:
        """Subtle's licence or the third-party notices, from the installed app's legal folder."""
        folder = legal_dir()
        if folder is None or name not in ("LICENSE.txt", "THIRD-PARTY-NOTICES.txt"):
            raise FileNotFoundError("The licences come with the installed app")
        if sys.platform == "win32":
            os.startfile(folder / name)
        return {}

    def shutdown(self) -> None:
        self.closing = True  # notes need the language model, which stops below; api_notes catches up later
        while True:  # a meeting starting or saving (Stop, then Quit at once) finishes first
            with self.lock:
                if not (self.starting or self.stopping):
                    break
            time.sleep(0.1)
        if self.session:
            self.api_stop()
        with self.lock:
            if self.unload_timer:
                self.unload_timer.cancel()
        llm.stop()


def _translated_to(about: str) -> str | None:
    """The language a session was translated into, from its header ("… · Translate to: Russian · …")."""
    found = re.search(r"Translate to: ([^·\n]+)", about)
    named = found[1].strip() if found else None
    return next((code for code, name in languages.TARGET.items() if named in (code, name)), None)


FEEDBACK = "hello@appkin.dev"


def feedback_url(version: str | None, details: list[str]) -> str:
    """mailto: the developer, the subject naming the version, the body ready for the user's words."""
    subject = f"Subtle {version}" if version else "Subtle"
    body = "\n".join(["", "", "---", "Sent from Subtle. What helps to answer:", *details])
    return f"mailto:{FEEDBACK}?" + urllib.parse.urlencode({"subject": subject, "body": body},
                                                         quote_via=urllib.parse.quote)


SOURCE = "https://github.com/muspelheim/subtle"


def source_url(version: str | None) -> str:
    """The source of this version, tagged v<version>; the repository when the version is unknown (run.cmd)."""
    return f"{SOURCE}/tree/v{urllib.parse.quote(version)}" if version else SOURCE


def legal_dir() -> Path | None:
    """The installed Windows app's legal folder (LICENSE.txt, THIRD-PARTY-NOTICES.txt), beside its core."""
    if not getattr(sys, "frozen", False) or sys.platform != "win32":
        return None
    folder = Path(sys.executable).resolve().parent.parent / "legal"
    return folder if folder.is_dir() else None
