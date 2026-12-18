"""User settings, kept as JSON next to the models."""

from __future__ import annotations

import json
import threading

from . import languages, models

DEFAULTS = {
    "preferred_languages": [],   # the locales Auto-detect picks from, also first in the lists; [] = any
    # Meeting
    "meeting_device": None,      # device label; None = the default speakers
    "mic_device": None,          # device label; None = Windows' default mic, "off" = none
    "speech_language": None,     # locale such as "en-US"; None = detect
    "target_language": None,     # translation target; None = transcribe only. The welcome asks
    "file_target": "meeting",    # follow meetings, a separate language, or None for transcription only
    "live_summary": None,        # automatic locally or when the user opted into live replies
    "reply_enabled": False,      # opt in to additional model requests during calls and after recording
    "reply_language": "en",      # the two drafts
    "reply_translation": None,   # summary and translations follow the transcript target by default
    # Dictation
    "dictation_language": None,
    "dictation_target": "en",    # Shared with the draft editor. None keeps the original language.
    "dictation_mode": "hold",    # "hold" the hotkey, or "toggle" it
    "dictation_overlay": True,   # the on-screen pill while listening and working
    "dictation_style": "polish",  # The output styles in writing.py also apply to the hotkey.
    "writing_instructions": "",
    "keep_dictations": True,     # the history: what was said and typed, timings, audio (dictation.py)
    # Language model: translation, polished dictation, notes
    "llm_provider": "none",      # "local": Gemma here (llm.py); an API (cloud.py); a CLI (harness.py); "none" yet
    "llm_models": {},            # provider -> model; none: the provider's default. Keys: cloud.py, never here
    "llm_url": "",               # the "custom" provider's base URL
    # Models
    "final_model": models.DEFAULT_FINAL,
    "vocabulary": [],
    "replacements": [],          # [{"from": "cloud code", "to": "Claude Code"}]: corrections (rules.py)
    "unload_after_min": 5,       # models load when used and are freed after this long unused; 0 = never
    # Hotkeys. Dictation: Ctrl+Space is Handy's, Ctrl+Alt+Space the Claude app's.
    "hotkey_meeting": "<ctrl>+<alt>+m",
    "hotkey_dictation": "<ctrl>+<shift>+<space>",
    "full_screen_hotkeys": False,  # in a game or a full-screen video the keys are the app's
    # App
    "tray": True,
    "start_hidden": False,
    "autostart": False,
    "keep_sessions": 0,          # 0 = keep every recording
    "on_top": False,
    # Claude
    "claude_access": False,      # the MCP server (subtle/mcp.py) answers Claude only when on
    # Asked once
    "welcome_done": False,       # the first start's two questions: translation language, language model
    "consent_reminded": False,   # the first meeting's reminder to tell the others
    "autostart_offered": False,  # after the first dictation typed: start with Windows?
}
# What an install from before the welcome had without choosing it: it keeps them.
BEFORE_WELCOME = {"target_language": "ru", "llm_provider": "local", "welcome_done": True}


class Settings:
    def __init__(self):
        self.file = models.data_dir() / "settings.json"
        self.lock = threading.Lock()
        self.values = dict(DEFAULTS)
        try:
            saved = json.loads(self.file.read_text(encoding="utf-8"))
        except (OSError, ValueError):
            return
        if not isinstance(saved, dict):
            return
        # Older versions saved only non-default choices. Keep an explicit hotkey
        # preference, otherwise carry over the user's choice from the editor.
        if "writing_target" in saved:
            saved.setdefault("dictation_target", saved["writing_target"])
        if "writing_style" in saved:
            style = saved["writing_style"]
            saved.setdefault("dictation_style", "exact" if style == "translate" else style)
        self.values.update({k: v for k, v in saved.items() if k in DEFAULTS})
        if "welcome_done" not in saved:  # saved before the welcome: once, what it had is written down
            try:
                self.update({k: saved.get(k, v) for k, v in BEFORE_WELCOME.items()})
            except OSError:  # held by another program: kept in memory, written with the next change
                pass

    def __getitem__(self, key):
        with self.lock:
            return self._value(key)

    def _value(self, key):
        if key == "live_summary" and self.values[key] is None:
            return self.values["llm_provider"] == "local" or self.values["reply_enabled"]
        return self.values[key]

    def update(self, changes: dict) -> dict:
        """Apply the known keys of `changes`, save, and return what changed."""
        for key in ("reply_language", "reply_translation", "file_target"):
            if key not in changes or (key != "reply_language" and changes[key] is None):
                continue
            if changes[key] not in languages.TARGET and not (key == "file_target" and changes[key] == "meeting"):
                raise ValueError("Choose a supported language")
        for key in ("reply_enabled", "live_summary"):
            if key in changes and not isinstance(changes[key], bool):
                raise ValueError("Choose whether to enable the meeting feature")
        with self.lock:
            changed = {k: v for k, v in changes.items() if k in DEFAULTS and self.values[k] != v}
            self.values.update(changed)
            self.file.parent.mkdir(parents=True, exist_ok=True)
            part = self.file.with_suffix(".part")  # write then swap: a crash keeps the old file
            chosen = {k: v for k, v in self.values.items() if v != DEFAULTS[k]}  # new defaults reach everyone
            chosen["welcome_done"] = self.values["welcome_done"]  # always: it tells a file from before the welcome
            part.write_text(json.dumps(chosen, ensure_ascii=False, indent=2), encoding="utf-8")
            part.replace(self.file)
            return changed

    def snapshot(self) -> dict:
        with self.lock:
            return {**self.values, "live_summary": self._value("live_summary")}
