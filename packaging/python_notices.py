"""The third-party notices of what PyInstaller put in the core: Python itself, the
bootloader, and every distribution a collected module or file comes from, each with
its licence texts as the distribution ships them. Called by subtle-core.spec after
COLLECT, in the build venv (on the system the core is for), so the texts are the
ones of the exact versions bundled. legal.sh puts the file into the installer's
THIRD-PARTY-NOTICES.txt.
"""

from __future__ import annotations

import os
import sys
from importlib import metadata
from pathlib import Path

RULE = "-" * 78
LICENCE_FILE = ("LICENSE", "LICENCE", "COPYING", "NOTICE", "AUTHORS")


def top_levels(analysis) -> set[str]:
    """The top-level import names of everything collected: modules (archived or, like
    pynput, as files) and the files beside them (numpy/..., _portaudiowpatch.pyd)."""
    names = {name.split(".")[0] for name, _, _ in analysis.pure}
    for dest, _, _ in (*analysis.binaries, *analysis.datas):
        names.add(Path(dest).parts[0].split(".")[0])  # numpy.libs counts as numpy
    return names


def distributions(names: set[str]) -> list[metadata.Distribution]:
    owners = metadata.packages_distributions()
    found = {}
    for name in names:
        for dist_name in owners.get(name, []):
            dist = metadata.distribution(dist_name)
            found[dist.metadata["Name"].lower()] = dist
    found.setdefault("pyinstaller", metadata.distribution("pyinstaller"))  # its bootloader starts the core
    return [found[k] for k in sorted(found)]


def licence_texts(dist: metadata.Distribution) -> list[tuple[str, str]]:
    texts = []
    for file in dist.files or []:
        parts = Path(str(file)).parts
        if not parts[0].endswith(".dist-info") or len(parts) < 2:
            continue
        if parts[1] == "licenses" or Path(parts[-1]).stem.upper().startswith(LICENCE_FILE):
            path = Path(file.locate())
            text = path.read_text(encoding="utf-8", errors="replace") if path.is_file() else None
            if text:
                texts.append(("/".join(parts[1:]), text.strip()))
    return texts


def notices(analysis) -> str:
    out = ["PYTHON PARTS OF THE CORE (the core folder)", RULE, ""]
    python_licence = next((p for p in (Path(sys.base_prefix) / "LICENSE.txt", Path(os.__file__).parent / "LICENSE.txt")
                           if p.is_file()), None)
    out += [f"Python {sys.version.split()[0]}, with the libraries its build includes", ""]
    out += [python_licence.read_text(encoding="utf-8", errors="replace").strip() if python_licence
            else "Python Software Foundation License Version 2: https://docs.python.org/3/license.html", "", RULE, ""]
    for dist in distributions(top_levels(analysis)):
        meta = dist.metadata
        licence = meta.get("License-Expression") or meta.get("License") or ""
        urls = [meta.get("Home-page")] + [u.split(",", 1)[-1].strip() for u in meta.get_all("Project-URL") or []]
        out.append(f"{meta['Name']} {dist.version}")
        if licence and len(licence) < 200:  # some put the whole text here; it follows below anyway
            out.append(f"Licence: {licence}")
        if url := next((u for u in urls if u), None):
            out.append(url)
        if folder := {"pynput": "pynput", "python-xlib": "Xlib"}.get(meta["Name"].lower()):
            out.append(f"Shipped as its source files, in core/_internal/{folder}: you may change or replace them.")
        if meta["Name"].lower() == "soxr":
            out.append("Its source, with libsoxr's, is in sources/ beside this file.")
        for name, text in licence_texts(dist):
            out += ["", f"[{name}]", text]
        out += ["", RULE, ""]
    return "\n".join(out) + "\n"


def write(analysis, path: Path) -> None:
    path.write_text(notices(analysis), encoding="utf-8")
