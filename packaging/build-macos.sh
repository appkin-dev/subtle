#!/usr/bin/env bash
# Subtle for the Mac, built on a Mac for its own kind of processor: the core, the shell
# around it, signed, in a disk image and in the updater's archive.
#
#   packaging/build-macos.sh
#
# Out, in build/installers:
#   Subtle_VERSION_ARCH.dmg          what a person downloads (ARCH: arm64, or x64 on an Intel Mac)
#   Subtle_VERSION_ARCH.app.tar.gz   what the app updates itself with
#   Subtle_VERSION_ARCH.commit       the commit it is, "-dirty" after it if there was more
# To release them, put all three into build/mac of the computer that runs release.sh.
#
# It takes Xcode's command line tools (xcode-select --install), Rust (rustup.rs) and uv
# (docs.astral.sh/uv); Tauri's and cargo-about's commands are installed if they are missing.
#
# SUBTLE_SIGN_IDENTITY names a Developer ID certificate (security find-identity -v -p
# codesigning). Without one the app is signed ad hoc: for yourself, and macOS asks for its
# permissions again after each build. SUBTLE_NOTARY_PROFILE names the notary service's
# password in the keychain (xcrun notarytool store-credentials): then Apple notarizes it.
# SUBTLE_NOTARY_KEYCHAIN is the keychain that holds it, if not the default one (which is
# locked over ssh): a path, unlocked before the build.
set -euo pipefail

cd "$(dirname "$0")/.."

fail() {
  echo "build-macos.sh: $*" >&2
  exit 1
}

[[ "$(uname)" == Darwin ]] || fail "this builds on a Mac"
export PATH="$HOME/.cargo/bin:$HOME/.local/bin:/opt/homebrew/bin:/usr/local/bin:$PATH"
xcode-select -p >/dev/null 2>&1 || fail "no command line tools: run xcode-select --install"
command -v cargo >/dev/null || fail "no Rust: install it from https://rustup.rs"
command -v uv >/dev/null || fail "no uv: install it from https://docs.astral.sh/uv"
identity="${SUBTLE_SIGN_IDENTITY:--}"
[[ -z "${SUBTLE_NOTARY_PROFILE:-}" || "$identity" != - ]] ||
  fail "Apple notarizes only what a Developer ID signs: set SUBTLE_SIGN_IDENTITY too"

pinned() {  # a version or checksum the Linux image is built with too
  sed -n "s/^ARG $1=//p" packaging/linux.Dockerfile
}
tool() {  # tool COMMAND CRATE [OPTION]...: cargo's, at the version the Linux image has
  local version
  version="$(sed -n "s/.*$2@\([0-9.]*\).*/\1/p" packaging/linux.Dockerfile)"
  [[ "$(cargo "$1" --version 2>/dev/null)" == *" $version" ]] || cargo install --locked "$2@$version" "${@:3}"
}
tool tauri tauri-cli
tool about cargo-about --features cli

case "$(uname -m)" in
  arm64) arch=arm64 ;;
  x86_64) arch=x64 ;;
  *) fail "no Subtle for $(uname -m)" ;;
esac

# uv's Python for the core: plain files, not a framework full of links.
uv python install --managed-python 3.12
python="$(uv python find --no-project --managed-python 3.12)"
setting() {  # setting FILE KEY...: a value in a JSON file
  "$python" -c 'import functools, json, sys
print(functools.reduce(dict.get, sys.argv[2:], json.load(open(sys.argv[1]))))' "$@"
}
version="$(setting app/tauri.conf.json version)"
MACOSX_DEPLOYMENT_TARGET="$(setting app/tauri.macos.conf.json bundle macOS minimumSystemVersion)"
export MACOSX_DEPLOYMENT_TARGET
commit="$(git rev-parse HEAD)"
[[ -z "$(git status --porcelain)" ]] || commit+=-dirty

rm -rf build/venv build/core/subtle-core
"$python" packaging/build_core.py
rm -rf build/venv

# FFmpeg, and the source of libsoxr that the notices offer: once for each version.
ffmpeg="$PWD/build/ffmpeg-$(pinned FFMPEG)-$arch"
[[ -f "$ffmpeg/configure.txt" ]] || sh packaging/ffmpeg.sh "$(pinned FFMPEG)" "$(pinned FFMPEG_SHA256)" "$ffmpeg" native
cp "$ffmpeg/ffmpeg" build/core/subtle-core/
soxr="$PWD/build/soxr-$(pinned SOXR).tar.gz"
[[ -f "$soxr" ]] || curl -fsSL -o "$soxr" "https://files.pythonhosted.org/packages/source/s/soxr/$(basename "$soxr")"
echo "$(pinned SOXR_SHA256)  $soxr" | shasum -a 256 -c -
packaging/legal.sh macos "$ffmpeg" "$soxr"

export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/app/target}"
(cd app && cargo tauri build --bundles app)
app="$CARGO_TARGET_DIR/release/bundle/macos/Subtle.app"
[[ -d "$app" ]] || fail "$app was not built"

# Signed inside out: every program and library of the core, then the app, which seals them.
sign=(codesign --force --sign "$identity")
if [[ "$identity" != - ]]; then
  sign+=(--timestamp --options runtime --entitlements packaging/macos.entitlements)
fi
find "$app/Contents/Resources" -type f -print0 | while IFS= read -r -d '' file; do
  if [[ "$(file -b "$file")" == *Mach-O* ]]; then "${sign[@]}" "$file"; fi
done
"${sign[@]}" "$app"
codesign --verify --deep --strict --verbose=2 "$app"

# The disk image: the app, and a link to drag it onto.
out="$PWD/build/installers"
name="Subtle_${version}_$arch"
mkdir -p "$out"
stage="$(mktemp -d)"
ditto "$app" "$stage/Subtle.app"
ln -s /Applications "$stage/Applications"
hdiutil create -volname Subtle -srcfolder "$stage" -ov -format UDZO "$out/$name.dmg"
if [[ "$identity" != - ]]; then codesign --force --sign "$identity" --timestamp "$out/$name.dmg"; fi
if [[ -n "${SUBTLE_NOTARY_PROFILE:-}" ]]; then
  notary=(--keychain-profile "$SUBTLE_NOTARY_PROFILE")
  if [[ -n "${SUBTLE_NOTARY_KEYCHAIN:-}" ]]; then notary+=(--keychain "$SUBTLE_NOTARY_KEYCHAIN"); fi
  xcrun notarytool submit "$out/$name.dmg" "${notary[@]}" --wait
  xcrun stapler staple "$out/$name.dmg"
  xcrun stapler staple "$app"
fi
COPYFILE_DISABLE=1 tar -czf "$out/$name.app.tar.gz" -C "$(dirname "$app")" Subtle.app
echo "$commit" >"$out/$name.commit"
ls -la "$out"
