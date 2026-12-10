#!/bin/sh
# The Windows installer, cross-compiled in Docker (packaging/build.Dockerfile), from
# the Windows core in build/core/subtle-core (packaging/build_core.py, run on Windows).
# On the way it adds the image's LGPL ffmpeg.exe to the core (also left in build/ffmpeg
# for run.cmd) and gathers build/legal (legal.sh), which the installer puts in legal\.
# Out: build/installers/Subtle_<version>_x64-setup.exe
set -e
cd "$(dirname "$0")/.."
test -x build/core/subtle-core/subtle-core.exe || { echo "no Windows core in build/core/subtle-core" >&2; exit 1; }
mkdir -p build/installers
docker run --rm -v "$PWD":/src -v subtle-cargo:/usr/local/cargo/registry -v subtle-target:/target \
  -v subtle-xwin:/root/.cache/cargo-xwin -e CARGO_TARGET_DIR=/target -w /src/app subtle-build sh -c '
    trap "chown -R '"$(id -u):$(id -g)"' /src/app /src/build" EXIT
    set -e
    cp /opt/ffmpeg/ffmpeg.exe /src/build/core/subtle-core/
    mkdir -p /src/build/ffmpeg && cp /opt/ffmpeg/ffmpeg.exe /src/build/ffmpeg/
    /src/packaging/legal.sh windows /opt/ffmpeg /opt/sources/soxr-*.tar.gz
    bundle=/target/x86_64-pc-windows-msvc/release/bundle/nsis
    rm -rf "$bundle"
    cargo tauri build --runner cargo-xwin --target x86_64-pc-windows-msvc
    cp "$bundle"/*-setup.exe /src/build/installers/'
ls -la build/installers
