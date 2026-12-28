#!/bin/sh
# Subtle for Linux, built in Docker (packaging/linux.Dockerfile) on the oldest system it is to
# run on: one program with the speech engine (transcribe.cpp, built from source by cargo) in it.
# Out: build/installers/Subtle_<version>_amd64.AppImage (updates itself) and .deb (does not)
set -e
cd "$(dirname "$0")/.."
mkdir -p build/installers
# linuxdeploy (an AppImage itself) runs unpacked: a container has no FUSE. It must not put the
# system's Vulkan beside Subtle: the graphics driver needs the system's own.
# The speech engine is for any x64 processor with AVX2, as on Windows (build-transcribe.ps1):
# ggml would tune it to this one, and it would crash on those that lack an instruction. CMake
# keeps the flags of its first run, so a volume built with others is cleared of it.
cpu="-DGGML_NATIVE=OFF -DGGML_AVX=ON -DGGML_AVX2=ON -DGGML_FMA=ON -DGGML_F16C=ON -DGGML_BMI2=ON"
docker run --rm -v "$PWD":/src -v subtle-linux-cargo:/usr/local/cargo/registry -v subtle-linux-target:/target \
  -v subtle-linux-tools:/root/.cache -e CARGO_TARGET_DIR=/target -e APPIMAGE_EXTRACT_AND_RUN=1 -e NO_STRIP=1 \
  -e LINUXDEPLOY_EXCLUDED_LIBRARIES="libvulkan*" -e TRANSCRIBE_CMAKE_ARGS="$cpu" \
  -w /src subtle-build-linux sh -c '
    trap "chown -R '"$(id -u):$(id -g)"' /src/app /src/build" EXIT
    set -e
    packaging/legal.sh linux
    bundle=/target/release/bundle
    rm -rf "$bundle"
    if [ "$(cat /target/transcribe-cpu 2>/dev/null)" != "$TRANSCRIBE_CMAKE_ARGS" ]; then
      rm -rf /target/*/build/transcribe-cpp-sys*
      echo "$TRANSCRIBE_CMAKE_ARGS" >/target/transcribe-cpu
    fi
    cd app
    cargo tauri build --config tauri.bundle.json -- --locked --features vulkan
    # Check ggml itself. TinyASR also compiles runtime-dispatched VNNI kernels
    # into the executable, including on machines that will only run AVX2.
    ggml=$(find /target/release/build/transcribe-cpp-sys* -path "*/out/lib/libggml-cpu.a" -print)
    test -n "$ggml"
    for lib in $ggml; do
      objdump -d "$lib" > /tmp/ggml-disassembly
      if grep -q vpdpbusd /tmp/ggml-disassembly; then
        echo "build-linux.sh: the speech engine is tuned to this processor" >&2
        exit 1
      fi
    done
    cp "$bundle"/appimage/*.AppImage "$bundle"/deb/*.deb /src/build/installers/'
ls -la build/installers
