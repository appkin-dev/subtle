"""Build the Ubuntu 24.04 amd64 desktop package on Linux or Windows.

The package uses Ubuntu's Python 3.12 and GTK bindings. The pinned manylinux
wheels live under /usr/lib/subtle, outside the system's Python import path.
There are no maintainer scripts, network requests or pip installs at install time.
"""

from __future__ import annotations

import argparse
import gzip
import hashlib
import io
import json
import subprocess
import sys
import tarfile
import tempfile
import zipfile
from pathlib import Path, PurePosixPath

ROOT = Path(__file__).resolve().parents[1]
LOCK = ROOT / "packaging/ubuntu-wheels.txt"
LIB = "usr/lib/subtle/"
DEPS = ("python3 (>= 3.12), python3 (<< 3.13), python3-gi, gir1.2-gtk-3.0, gir1.2-webkit2-4.1, "
        "pulseaudio-utils, ffmpeg, xdg-utils, libvulkan1, libc6, libgcc-s1, libstdc++6, zlib1g")


def download(folder: Path) -> None:
    subprocess.run([sys.executable, "-m", "pip", "download", "--disable-pip-version-check",
                    "--only-binary=:all:", "--no-deps", "--require-hashes", "--dest", str(folder),
                    "--platform", "manylinux_2_28_x86_64", "--implementation", "cp",
                    "--python-version", "312", "--abi", "cp312", "-r", str(LOCK)], check=True)


def wheels(folder: Path):
    wanted = {line.split("--hash=sha256:")[1].strip(): line.split()[0]
              for line in LOCK.read_text().splitlines() if line and not line.startswith("#")}
    for file in sorted(folder.glob("*.whl")):
        digest = hashlib.sha256(file.read_bytes()).hexdigest()
        if digest in wanted:
            wanted.pop(digest)
            yield file
    if wanted:
        raise ValueError(f"Missing wheel or incorrect SHA-256 for {', '.join(wanted.values())}")


def files(folder: Path):
    yield "usr/bin/subtle", b'#!/bin/sh\nexec /usr/lib/subtle/run.sh "$@"\n', 0o755
    yield LIB + "run.sh", (ROOT / "run.sh").read_bytes().replace(b"\r\n", b"\n"), 0o755
    yield "usr/share/applications/subtle.desktop", (ROOT / "packaging/subtle.desktop").read_bytes(), 0o644
    yield "usr/share/icons/hicolor/128x128/apps/subtle.png", (ROOT / "app/icons/128x128.png").read_bytes(), 0o644
    yield "usr/share/doc/subtle/copyright", (ROOT / "LICENSE").read_bytes(), 0o644
    yield "usr/share/doc/subtle/downloaded.txt", (ROOT / "packaging/legal/downloaded.txt").read_bytes(), 0o644
    for path in sorted((ROOT / "subtle").rglob("*")):
        if path.is_file() and (path.suffix == ".py" or "web" in path.relative_to(ROOT).parts):
            yield LIB + path.relative_to(ROOT).as_posix(), path.read_bytes(), 0o644
    for wheel in wheels(folder):
        with zipfile.ZipFile(wheel) as package:
            for info in package.infolist():
                if info.is_dir():
                    continue
                path = PurePosixPath(info.filename)
                if path.is_absolute() or ".." in path.parts or path.parts[0].endswith(".data"):
                    raise ValueError(f"Unexpected wheel path {path}")
                yield LIB + str(path), package.read(info), 0o644


def archive(entries) -> tuple[bytes, int]:
    buf = io.BytesIO()
    size = 0
    with tarfile.open(fileobj=buf, mode="w", format=tarfile.GNU_FORMAT) as tar:
        seen = set()
        for name, data, mode in entries:
            for parent in reversed(PurePosixPath(name).parents):
                if parent == PurePosixPath(".") or str(parent) in seen:
                    continue
                directory = tarfile.TarInfo(f"./{parent}/")
                directory.type, directory.mode = tarfile.DIRTYPE, 0o755
                tar.addfile(directory)
                seen.add(str(parent))
            if name in seen:
                raise ValueError(f"Duplicate package file {name}")
            seen.add(name)
            item = tarfile.TarInfo("./" + name)
            item.size, item.mode = len(data), mode
            size += (len(data) + 1023) // 1024
            tar.addfile(item, io.BytesIO(data))
    return gzip.compress(buf.getvalue(), compresslevel=6, mtime=0), size


def build(folder: Path, output: Path) -> Path:
    version = json.loads((ROOT / "app/tauri.conf.json").read_text(encoding="utf-8"))["version"]
    data, size = archive(files(folder))
    control = f"""Package: subtle
Version: {version}-1
Section: sound
Priority: optional
Architecture: amd64
Maintainer: Subtle local build <builder@localhost>
Installed-Size: {size}
Depends: {DEPS}
Recommends: gir1.2-ayatanaappindicator3-0.1
Homepage: https://github.com/muspelheim/subtle
Description: Live meeting captions, translation and dictation
 Transcribe conversations and audio files, translate each line and review notes.
"""
    metadata, _ = archive([("control", control.encode(), 0o644)])
    output.mkdir(parents=True, exist_ok=True)
    file = output / f"subtle_{version}-1_amd64.deb"
    # Debian binary format 2.0 is a Unix ar archive of these three members.
    with file.open("wb") as stream:
        stream.write(b"!<arch>\n")
        for name, blob in (("debian-binary", b"2.0\n"), ("control.tar.gz", metadata), ("data.tar.gz", data)):
            stream.write(f"{name:<16}{0:<12}{0:<6}{0:<6}{'100644':<8}{len(blob):<10}`\n".encode())
            stream.write(blob)
            if len(blob) % 2:
                stream.write(b"\n")
    return file


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--wheels", type=Path, help="reuse a local directory of pinned Linux wheels")
    parser.add_argument("--output", type=Path, default=ROOT / "build/installers")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as tmp:
        if not args.wheels:
            download(Path(tmp))
        print(build(args.wheels or Path(tmp), args.output))


if __name__ == "__main__":
    main()
