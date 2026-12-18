#!/usr/bin/env bash
# Subtle for the Mac, built on a Mac for its own kind of processor: one program with the
# speech engine (transcribe.cpp on Metal) in it, signed, in a disk image and in the
# updater's archive.
#
#   packaging/build-macos.sh
#
# Out, in build/installers:
#   Subtle_VERSION_ARCH.dmg          what a person downloads (ARCH: arm64, or x64 on an Intel Mac)
#   Subtle_VERSION_ARCH.app.tar.gz   what the app updates itself with
#   Subtle_VERSION_ARCH.commit       the commit it is, "-dirty" after it if there was more
# To release them, put all three into build/mac of the computer that runs release.sh.
#
# It takes Xcode's command line tools (xcode-select --install), CMake (brew install cmake) and
# Rust (rustup.rs); Tauri's and cargo-about's commands are installed if they are missing.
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
command -v cmake >/dev/null || fail "no CMake: brew install cmake"
identity="${SUBTLE_SIGN_IDENTITY:--}"
[[ -z "${SUBTLE_NOTARY_PROFILE:-}" || "$identity" != - ]] ||
  fail "Apple notarizes only what a Developer ID signs: set SUBTLE_SIGN_IDENTITY too"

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

setting() {  # setting FILE KEY: a top-level or "minimumSystemVersion" string in a JSON file
  sed -n "s/.*\"$2\": *\"\([^\"]*\)\".*/\1/p" "$1" | head -n 1
}
version="$(setting app/tauri.conf.json version)"
MACOSX_DEPLOYMENT_TARGET="$(setting app/tauri.macos.conf.json minimumSystemVersion)"
export MACOSX_DEPLOYMENT_TARGET
commit="$(git rev-parse HEAD)"
[[ -z "$(git status --porcelain)" ]] || commit+=-dirty

packaging/legal.sh macos

export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/app/target}"
(cd app && cargo tauri build --config tauri.bundle.json --bundles app -- --locked)
app="$CARGO_TARGET_DIR/release/bundle/macos/Subtle.app"
[[ -d "$app" ]] || fail "$app was not built"

# Signed inside out: every program and library in it, then the app, which seals them.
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
