#!/usr/bin/env bash
# Puts one released version of Subtle on GitHub: the tag v<VERSION> on the commit it was built
# from, pushed, and a GitHub release with each system's files, their signatures and SHA256SUMS.
# The files go up without the version in their names (Subtle-x64-setup.exe), so that
# releases/latest/download/<name> is always the latest one: the Download buttons point there.
#
#   packaging/github-release.sh VERSION
#
# release.sh runs it after publishing to updates.subtle.appkin.dev; run it by hand for a version
# built with --no-publish and published later. The files come from
# build/release/VERSION, as release.sh left them; the commit from the tag, if there is one, or
# else from build/release/VERSION/commit, which release.sh writes. Settings › About › Source code
# opens the tag, so it must be the very commit they were built from.
set -euo pipefail

cd "$(dirname "$0")/.."

fail() {
  echo "github-release.sh: $*" >&2
  exit 1
}

version="${1:-}"
[[ $# -eq 1 && "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || fail "usage: github-release.sh VERSION"
tag="v$version"
out="build/release/$version"
setup="$out/Subtle_${version}_x64-setup.exe"
[[ -f "$setup" && -f "$setup.sig" ]] || fail "no signed installer in $out: build it with release.sh"

if git rev-parse -q --verify "refs/tags/$tag" >/dev/null; then
  commit="$(git rev-parse "$tag^{commit}")"
else
  [[ -s "$out/commit" ]] || fail "no tag $tag, and no $out/commit to say what $version was built from"
  commit="$(cat "$out/commit")"
fi
built="$(git show "$commit:app/tauri.conf.json" | python3 -c 'import json, sys; print(json.load(sys.stdin)["version"])')"
[[ "$built" == "$version" ]] || fail "$commit is version $built, not $version"
git rev-parse -q --verify "refs/tags/$tag" >/dev/null || git tag -a "$tag" -m "Subtle $version" "$commit"
git push --quiet origin "refs/tags/$tag"

gh release view "$tag" >/dev/null 2>&1 && fail "GitHub already has the release $tag"

# Each file under its stable name: Subtle_0.5.0_x64-setup.exe is Subtle-x64-setup.exe.
stage="$(mktemp -d)"
trap 'rm -rf "$stage"' EXIT
for file in "$out/Subtle_${version}"_*; do
  cp "$file" "$stage/Subtle-${file##*/Subtle_${version}_}"
done
(cd "$stage" && for file in Subtle-*; do [[ "$file" == *.sig ]] || sha256sum "$file"; done >SHA256SUMS)
download() {  # download FILE TEXT: a line about it, if this version has it
  if [[ -f "$stage/$1" ]]; then
    printf -- '- **[%s](https://github.com/appkin-dev/subtle/releases/download/%s/%s)** %s\n' "$1" "$tag" "$1" "$2"
  fi
}
mac="macOS 14.6 or later: drag it onto Applications. If macOS does not let it open, allow it in System Settings › Privacy & Security."
downloads="$(
  download Subtle-x64-setup.exe "for Windows 10 or 11, 64-bit. The installer is not code-signed yet: if SmartScreen stops it, click More info, then Run anyway."
  download Subtle-x64.exe "the same for Windows as one program to run from anywhere, without installing: it does not update itself."
  download Subtle-arm64.dmg "for a Mac with Apple silicon, $mac"
  download Subtle-x64.dmg "for an Intel Mac, $mac"
  download Subtle-amd64.AppImage "for Linux, 64-bit (Ubuntu 22.04, or as new): make it executable and run it."
  download Subtle-amd64.deb "for Ubuntu 22.04 or Debian 12 and later. It does not update itself."
)"
previous="$(git describe --tags --abbrev=0 "$tag^" 2>/dev/null || true)"
if [[ -n "$previous" ]]; then
  changes="$(git log --reverse --format='- %s' "$previous..$tag")"
else
  changes="- The first release on GitHub."
fi
notes="$(cat <<EOF
## Download

$downloads

Subtle already installed updates itself to this version.

Each \`.sig\` is the updater's signature of that file, by the key in \`app/updater.pub\`; \`SHA256SUMS\` holds the files' SHA-256. The source of this version is this tag.

## Changes

$changes
EOF
)"
gh release create "$tag" "$stage"/* \
  --verify-tag --latest --title "Subtle $version" --notes "$notes"
