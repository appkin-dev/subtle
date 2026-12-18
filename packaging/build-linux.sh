#!/bin/sh
# Subtle for Linux, built in Docker (packaging/linux.Dockerfile) on the oldest system it is to
# run on: one program with the speech engine (transcribe.cpp, built from source by cargo) in it.
# Out: build/installers/Subtle_<version>_amd64.AppImage (updates itself) and .deb (does not)
set -e
cd "$(dirname "$0")/.."
mkdir -p build/installers
# linuxdeploy (an AppImage itself) runs unpacked: a container has no FUSE. It must not put the
# system's Vulkan beside Subtle: the graphics driver needs the system's own.
docker run --rm -v "$PWD":/src -v subtle-linux-cargo:/usr/local/cargo/registry -v subtle-linux-target:/target \
  -v subtle-linux-tools:/root/.cache -e CARGO_TARGET_DIR=/target -e APPIMAGE_EXTRACT_AND_RUN=1 -e NO_STRIP=1 \
  -e LINUXDEPLOY_EXCLUDED_LIBRARIES="libvulkan*" \
  -w /src subtle-build-linux sh -c '
    trap "chown -R '"$(id -u):$(id -g)"' /src/app /src/build" EXIT
    set -e
    packaging/legal.sh linux
    bundle=/target/release/bundle
    rm -rf "$bundle"
    cd app
    cargo tauri build --config tauri.bundle.json -- --locked --features vulkan
    cp "$bundle"/appimage/*.AppImage "$bundle"/deb/*.deb /src/build/installers/'
ls -la build/installers
