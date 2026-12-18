# Builds Subtle for Linux. On the oldest system it is to run on: what is built on a newer one
# asks for that one's libc.
#   docker build -f packaging/linux.Dockerfile -t subtle-build-linux packaging
FROM ubuntu:22.04

# The window (WebKitGTK), sound (ALSA's headers for cpal), the speech engine (CMake, and
# Vulkan's headers and shader compiler for its GPU backend).
RUN apt-get update && apt-get install -y --no-install-recommends \
        build-essential ca-certificates cmake curl file patchelf pkg-config xdg-utils xz-utils git \
        libwebkit2gtk-4.1-dev libayatana-appindicator3-dev librsvg2-dev libxdo-dev libssl-dev \
        libasound2-dev libvulkan-dev glslc \
    && rm -rf /var/lib/apt/lists/*
ENV RUSTUP_HOME=/usr/local/rustup CARGO_HOME=/usr/local/cargo PATH=/usr/local/cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
RUN curl -fsSL https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain 1.100.1
ARG BINSTALL=1.26.2
RUN curl -fsSL "https://github.com/cargo-bins/cargo-binstall/releases/download/v${BINSTALL}/cargo-binstall-x86_64-unknown-linux-musl.tgz" \
        | tar xz -C /usr/local/cargo/bin \
    && cargo binstall --no-confirm --locked tauri-cli@2.13.0 cargo-about@0.9.3
