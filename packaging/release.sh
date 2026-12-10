#!/usr/bin/env bash
# Builds, signs and publishes one version of Subtle for Windows and Linux, from WSL on the
# owner's machine (no CI), with the Mac's files if they are there.
#
#   packaging/release.sh VERSION [--no-publish]
#
# 1. VERSION must be app/tauri.conf.json's and app/Cargo.toml's version.
# 2. The core is built on Windows (packaging/build_core.py, with the py launcher's 3.12)
#    in a copy of the commit under %TEMP%.
# 3. The installer is cross-compiled in Docker (packaging/build-windows.sh) in a copy of
#    the commit, build/release-src: what is released is what is committed. Then Linux's
#    AppImage and .deb are built there (packaging/build-linux.sh). The Mac's files
#    (packaging/build-macos.sh, run on a Mac) are taken from build/mac, if they are of the
#    same commit; without them this version is not for the Mac.
# 4. What the app updates itself with is signed for VERSION with the updater's private key, ~/.config/subtle/updater.key
#    (SUBTLE_UPDATER_KEY), whose password is asked first (one line on stdin) and tried on
#    a scratch file before anything is built; it is never stored. The signature must be
#    by app/updater.pub's key.
# 5. infra's subtle/publish.sh (SUBTLE_INFRA, default ~/lab/infra) puts build/release/VERSION
#    on updates.subtle.appkin.dev, and packaging/github-release.sh tags the commit vVERSION and
#    makes the GitHub release, unless --no-publish.
set -euo pipefail

cd "$(dirname "$0")/.."
ROOT="$PWD"
KEY="${SUBTLE_UPDATER_KEY:-$HOME/.config/subtle/updater.key}"
INFRA="${SUBTLE_INFRA:-$HOME/lab/infra}"

fail() {
  echo "release.sh: $*" >&2
  exit 1
}

usage="usage: release.sh VERSION [--no-publish]"
version="${1:-}"
publish=1
case "$#:${2:-}" in
  1:) ;;
  2:--no-publish) publish=0 ;;
  *) fail "$usage" ;;
esac
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || fail "$usage"
conf="$(python3 -c 'import json; print(json.load(open("app/tauri.conf.json"))["version"])')"
crate="$(sed -n 's/^version = "\(.*\)"$/\1/p' app/Cargo.toml | head -n 1)"
[[ "$conf" == "$version" && "$crate" == "$version" ]] ||
  fail "app/tauri.conf.json says $conf and app/Cargo.toml $crate: set both to $version"
grep -q '^PLACEHOLDER' app/updater.pub && fail "app/updater.pub holds the placeholder: a release must update itself"
[[ -r "$KEY" ]] || fail "no updater key at $KEY"
[[ -z "$(git status --porcelain)" ]] || fail "commit first: a release is built from a commit"
for image in subtle-build subtle-build-linux; do
  docker image inspect "$image" >/dev/null 2>&1 || fail "no Docker image $image: build it (docs/development.md, Installers)"
done
commit="$(git rev-parse HEAD)"
mac=()
for arch in arm64 x64; do
  name="build/mac/Subtle_${version}_$arch"
  if [[ ! -f "$name.app.tar.gz" ]]; then
    echo "no $name.app.tar.gz: this version will not be for that Mac"
  elif [[ "$(cat "$name.commit" 2>/dev/null)" != "$commit" ]]; then
    fail "$name.app.tar.gz is not of this commit: build it again, or take it out of build/mac"
  else
    mac+=("$name.app.tar.gz" "$name.dmg")
  fi
done

# sign DIR FILE: FILE.sig beside it, for this version. The password goes in on stdin:
# not on a command line, nor in the container's settings.
sign() {
  printf '%s\n' "$password" | docker run --rm -i -v "$1":/out -v "$KEY":/key/updater.key:ro \
    subtle-build sh -c 'IFS= read -r TAURI_SIGNING_PRIVATE_KEY_PASSWORD && export TAURI_SIGNING_PRIVATE_KEY_PASSWORD &&
      cargo tauri signer sign --private-key-path /key/updater.key --app-version "$1" "/out/$2" >/dev/null &&
      chown "$3" /out/*' sh "$version" "$2" "$(id -u):$(id -g)"
}
IFS= read -r -s -p "Password of $KEY: " password || fail "no password"
echo
scratch="$(mktemp -d)"
echo "a wrong password should fail now, not after the build" >"$scratch/try"
sign "$scratch" try >/dev/null 2>&1 || { rm -rf "$scratch"; fail "that password does not open $KEY"; }
rm -rf "$scratch"

# 2. The core, on Windows. The builds read nothing from stdin. Windows' programs by their
# full paths: a shell started by systemd (a terminal under herdr) lacks the Windows PATH
# WSL adds, but cmd.exe has it and knows where py.exe is.
exec </dev/null
cmd=/mnt/c/Windows/System32/cmd.exe
windows() {  # a path cmd.exe prints, as WSL sees it
  local path
  path="$("$cmd" /c "$1" 2>/dev/null | head -n 1 | tr -d '\r')"
  [[ -n "$path" ]] && wslpath "$path"
}
temp="$(windows 'echo %TEMP%')/subtle-release" || fail "$cmd does not answer: is WSL's interop on?"
py="$(windows 'where py.exe')" || fail "no py.exe on Windows: install Python 3.12 with its py launcher"
rm -rf "$temp" && mkdir -p "$temp"
git archive HEAD subtle packaging requirements.txt | tar -x -C "$temp"
(cd "$temp" && "$py" -3.12 packaging/build_core.py)

# 3. The installer, from the commit too.
src="$ROOT/build/release-src"
rm -rf "$src" && mkdir -p "$src/build/core"
git archive HEAD | tar -x -C "$src"
cp -R "$temp/build/core/subtle-core" "$src/build/core/"
"$src/packaging/build-windows.sh"
setup="$src/build/installers/Subtle_${version}_x64-setup.exe"
[[ -f "$setup" ]] || fail "$setup was not built"
"$src/packaging/build-linux.sh"
appimage="$src/build/installers/Subtle_${version}_amd64.AppImage"
[[ -f "$appimage" ]] || fail "$appimage was not built"

# 4. The signatures, bound to the version (the app requires it: requireSignedVersion).
out="build/release/$version"
rm -rf "$out" && mkdir -p "$out"
cp "$setup" "$appimage" "${appimage%.AppImage}.deb" "${mac[@]}" "$out/"
echo "$commit" >"$out/commit"  # what github-release.sh tags
for file in "$out"/*.exe "$out"/*.AppImage "$out"/*.app.tar.gz; do
  [[ -f "$file" ]] || continue  # no Mac's
  sign "$ROOT/$out" "$(basename "$file")"
  python3 -I "$INFRA/subtle/verify_minisign.py" app/updater.pub "$file" "$file.sig" ||
    fail "the signature of $file is not by app/updater.pub's key"
done
unset password

# 5. Out.
if [[ $publish -eq 1 ]]; then
  "$INFRA/subtle/publish.sh" "$version" "$out"
  packaging/github-release.sh "$version"
else
  echo "built and signed in $out; publish with $INFRA/subtle/publish.sh $version $out" \
    "and then packaging/github-release.sh $version"
fi
