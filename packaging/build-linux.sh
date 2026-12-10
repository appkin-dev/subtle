#!/bin/sh
# Subtle for Linux, built in Docker (packaging/linux.Dockerfile): the core, then the shell
# around it. build/core/subtle-core is then the Linux core.
# Out: build/installers/Subtle_<version>_amd64.AppImage (updates itself) and .deb (does not)
set -e
cd "$(dirname "$0")/.."
mkdir -p build/installers
# linuxdeploy (an AppImage itself) runs unpacked: a container has no FUSE. It must not strip
# the core's libraries (its strip is too old for some), nor put second copies of them or the
# system's Vulkan beside the shell's.
docker run --rm -v "$PWD":/src -v subtle-linux-cargo:/usr/local/cargo/registry -v subtle-linux-target:/target \
  -v subtle-linux-tools:/root/.cache -e CARGO_TARGET_DIR=/target -e APPIMAGE_EXTRACT_AND_RUN=1 -e NO_STRIP=1 -e PYTHONDONTWRITEBYTECODE=1 \
  -e LINUXDEPLOY_EXCLUDED_LIBRARIES="libvulkan*;libpython*;libggml*;libscipy*" \
  -w /src subtle-build-linux sh -c '
    trap "chown -R '"$(id -u):$(id -g)"' /src/app /src/build" EXIT
    set -e
    rm -rf build/venv build/core/subtle-core
    "$(readlink -f /opt/python3.12)/bin/python3.12" packaging/build_core.py
    rm -rf build/venv
    cp /opt/ffmpeg/ffmpeg build/core/subtle-core/
    packaging/legal.sh linux /opt/ffmpeg /opt/sources/soxr-*.tar.gz
    bundle=/target/release/bundle
    rm -rf "$bundle"
    cd app
    cargo tauri build
    cp "$bundle"/appimage/*.AppImage "$bundle"/deb/*.deb /src/build/installers/'
ls -la build/installers
