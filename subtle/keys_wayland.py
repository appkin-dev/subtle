"""Wayland: no app sees the keys of another or types into it. Hotkeys are shortcuts the user
sets in the system's settings (`subtle --dictate`, `subtle --meeting`, which reach the Subtle
that runs), and the text goes to the clipboard, by wl-copy, or is typed by wtype where the
desktop lets it (not GNOME or KDE).
"""

from __future__ import annotations

import shutil
import subprocess

COPIER = "To copy what you dictate, Subtle needs wl-clipboard: install it with your system's package manager"


class Keys:
    def __init__(self, hotkeys):
        self.hotkeys = hotkeys

    def start(self) -> None:
        if not (shutil.which("wl-copy") or shutil.which("wtype")):
            self.hotkeys.controller.set_keys_problem(COPIER)

    def stop(self) -> None:
        pass

    def paste(self, text: str) -> bool:
        """False: not typed, `text` is on the clipboard."""
        if _run("wtype", "-", input=text):  # not as an argument, which every program could read
            return True
        # X11's clipboard would not do: KDE leaves out what a window of no focus puts there.
        if not _run("wl-copy", input=text):
            raise RuntimeError(COPIER if not shutil.which("wl-copy") else "the clipboard refused the text")
        return False


def _run(*command: str, input: str | None = None) -> bool:
    if not shutil.which(command[0]):
        return False
    try:  # no pipes: wl-copy stays, holding the clipboard
        return subprocess.run(command, input=input, text=True, stdout=subprocess.DEVNULL,
                              stderr=subprocess.DEVNULL, timeout=10).returncode == 0
    except (OSError, subprocess.TimeoutExpired):
        return False
