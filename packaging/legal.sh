#!/bin/sh
# Gathers build/legal, which every installer ships beside Subtle: its licence and
# THIRD-PARTY-NOTICES.txt (the Rust crates compiled into it by cargo-about, transcribe.cpp
# and ggml among them, and the models it downloads).
#
#   legal.sh windows|linux|macos
#
# It takes cargo-about (cargo install --locked cargo-about --features cli).
set -eu
system="$1"
cd "$(dirname "$0")/.."
case "$system" in
  windows) targets='"x86_64-pc-windows-msvc"' ;;
  linux) targets='"x86_64-unknown-linux-gnu"' ;;
  macos) targets='"aarch64-apple-darwin", "x86_64-apple-darwin"' ;;
  *) echo "legal.sh windows|linux|macos" >&2; exit 1 ;;
esac
legal=build/legal
work="$(mktemp -d)"
rm -rf "$legal" && mkdir -p "$legal"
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
sed "s/^targets = .*/targets = [$targets]/" packaging/about.toml >"$work/about.toml"
cargo about generate --locked --fail -c "$work/about.toml" -m app/Cargo.toml -o "$work/rust.txt" packaging/about.hbs
sys="$(cargo metadata --format-version 1 --manifest-path app/Cargo.toml --locked 2>/dev/null |
  sed -n 's/.*"manifest_path":"\([^"]*transcribe-cpp-sys-[^"]*\)".*/\1/p' | head -n 1 | sed 's#\\\\#/#g')"  # JSON's \\ on Windows
{
  printf '%s\n' "SUBTLE: THIRD-PARTY NOTICES" "" \
    "Subtle is built on the open-source software below. Each part comes under its own" \
    "licence, whose text follows its entry. Subtle itself is under the GNU General Public" \
    "License 3.0 or later: LICENSE.txt." "" \
    "Everything in this list is compiled into the one program, Subtle: the speech engine" \
    "transcribe.cpp with ggml (MIT), SQLite (public domain), the window (Tauri) and the rest." ""
  if [ "$system" = linux ]; then
    printf '%s\n' "The AppImage also carries the system libraries its window is made with (WebKitGTK, GTK and" \
      "those they use, most of them under the LGPL), as Ubuntu 22.04 ships them: their licences" \
      "are in usr/share/doc inside it, their source in Ubuntu's archive (packages.ubuntu.com)." ""
  fi
  cat "$work/rust.txt"
  if [ -n "$sys" ] && [ -f "$(dirname "$sys")/THIRD-PARTY-LICENSES.md" ]; then
    printf '%s\n' "" "TRANSCRIBE.CPP: WHAT IT CARRIES" \
      "------------------------------------------------------------------------------"
    cat "$(dirname "$sys")/THIRD-PARTY-LICENSES.md"
  fi
  printf '\n'
  cat packaging/legal/downloaded.txt
} | lines >"$legal/THIRD-PARTY-NOTICES.txt"
rm -rf "$work"
