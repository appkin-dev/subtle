#!/bin/sh
# Gathers build/legal, which every build ships beside the core: Subtle's licence,
# THIRD-PARTY-NOTICES.txt (FFmpeg, the core's Python parts, the shell's Rust crates, the
# downloaded models), the licence texts, and the sources of the LGPL parts.
#
#   legal.sh windows|linux|macos FFMPEG SOXR
#
# FFMPEG is the folder ffmpeg.sh made, SOXR the python-soxr source archive. The core must be
# in build/core/subtle-core, and cargo-about installed.
set -eu
system="$1" ffmpeg="$2" soxr="$3"
cd "$(dirname "$0")/.."
wanted="soxr-$(sed -n 's/^soxr==//p' requirements.txt).tar.gz"
test "$(basename "$soxr")" = "$wanted" || { echo "requirements.txt wants $wanted, not $(basename "$soxr"): change SOXR where it is downloaded" >&2; exit 1; }
test -f build/core/subtle-core/THIRD-PARTY-PYTHON.txt || { echo "the core has no THIRD-PARTY-PYTHON.txt: build it again" >&2; exit 1; }
case "$system" in
  windows) program='core\ffmpeg.exe' targets='"x86_64-pc-windows-msvc"' ;;
  linux) program='core/ffmpeg' targets='"x86_64-unknown-linux-gnu"' ;;
  macos) program='core/ffmpeg' targets='"aarch64-apple-darwin", "x86_64-apple-darwin"' ;;
esac
legal=build/legal
work="$(mktemp -d)"
rm -rf "$legal" && mkdir -p "$legal/licenses" "$legal/sources"
cr="$(printf '\r')"
lines() {  # a text file's lines, ended as the system ends them
  if [ "$system" = windows ]; then sed "s/$cr\$//; s/\$/$cr/"; else sed "s/$cr\$//"; fi
}
{
  printf '%s\n' "Subtle, Copyright (C) 2026 Yauheni Padniuk (Appkin)" "" \
    "Subtle is free software: you can redistribute it and/or modify it under the terms of" \
    "the GNU General Public License as published by the Free Software Foundation, either" \
    "version 3 of the License, or (at your option) any later version." "" \
    "Subtle is distributed in the hope that it will be useful, but WITHOUT ANY WARRANTY;" \
    "without even the implied warranty of MERCHANTABILITY or FITNESS FOR A PARTICULAR" \
    "PURPOSE. See the GNU General Public License below for more details." "" ""
  cat LICENSE
} | lines >"$legal/LICENSE.txt"
cp "$ffmpeg"/ffmpeg-*.tar.xz "$soxr" "$legal/sources/"
tar -xJf "$ffmpeg"/ffmpeg-*.tar.xz -C "$work"
for text in COPYING.LGPLv2.1 COPYING.LGPLv3 COPYING.GPLv3; do cp "$work"/ffmpeg-*/"$text" "$legal/licenses/"; done
sed "s/^targets = .*/targets = [$targets]/" packaging/about.toml >"$work/about.toml"
cargo about generate --locked --fail -c "$work/about.toml" -m app/Cargo.toml -o "$work/rust.txt" packaging/about.hbs
{
  printf '%s\n' "SUBTLE: THIRD-PARTY NOTICES" "" \
    "Subtle is built on the open-source software below. Each part comes under its own" \
    "licence, whose text follows its entry or is in the licenses folder beside this file." \
    "Subtle itself is under the GNU General Public License 3.0 or later: LICENSE.txt." "" \
    "The parts under the GNU Lesser General Public License, and their source as shipped:" \
    "  FFmpeg     $program; source: sources/$(basename "$ffmpeg"/ffmpeg-*.tar.xz)" \
    "  libsoxr    in core/_internal/soxr (python-soxr); source: sources/$wanted"
  case "$system" in
    windows) echo "  pynput     core/_internal/pynput, its source files as they run" ;;
    linux) echo "  Xlib       core/_internal/Xlib (python-xlib), its source files as they run" ;;
  esac
  printf '%s\n' "Licence texts: licenses/COPYING.LGPLv2.1, licenses/COPYING.LGPLv3, licenses/COPYING.GPLv3" ""
  if [ "$system" = linux ]; then
    printf '%s\n' "The AppImage also carries the system libraries its window is made with (WebKitGTK, GTK and" \
      "those they use, most of them under the LGPL), as Ubuntu 22.04 ships them: their licences" \
      "are in usr/share/doc inside it, their source in Ubuntu's archive (packages.ubuntu.com)." ""
  fi
  printf '%s\n' "FFMPEG ($program)" \
    "------------------------------------------------------------------------------"
  cat "$ffmpeg/configure.txt"
  printf '%s\n' "" \
    "The ffmpeg program of FFmpeg (ffmpeg.org), which reads the audio of the files you" \
    "transcribe. No GPL or non-free part is in it. Licence: GNU Lesser General Public" \
    "License 2.1 or later (licenses/COPYING.LGPLv2.1). It is a program of its own: put" \
    "your own build in place of $program and Subtle uses that." ""
  cat build/core/subtle-core/THIRD-PARTY-PYTHON.txt "$work/rust.txt" packaging/legal/downloaded.txt
} | if [ "$system" = windows ]; then sed 's#core/_internal/\([a-z]*\)#core\\_internal\\\1#; s#: sources/#: sources\\#; s#licenses/COPYING#licenses\\COPYING#g'; else cat; fi \
  | lines >"$legal/THIRD-PARTY-NOTICES.txt"
rm -rf "$work"
