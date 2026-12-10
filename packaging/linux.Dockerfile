# Builds Subtle for Linux, the core too. On the oldest system it is to run on: what is built
# on a newer one asks for that one's libc.
#   docker build -f packaging/linux.Dockerfile -t subtle-build-linux packaging
FROM ubuntu:22.04

RUN apt-get update && apt-get install -y --no-install-recommends \
        build-essential ca-certificates curl file patchelf pkg-config xdg-utils xz-utils nasm \
        libwebkit2gtk-4.1-dev libayatana-appindicator3-dev librsvg2-dev libxdo-dev libssl-dev libvulkan1 \
    && rm -rf /var/lib/apt/lists/*
# FFmpeg for the Files page: audio-only, LGPL (packaging/ffmpeg.sh), with its source.
ARG FFMPEG=9.1
ARG FFMPEG_SHA256=1a4d394ae63d190a526cd052eb4415c156b5c5e2df37efab41a7de0b8fde2433
COPY ffmpeg.sh /usr/local/bin/ffmpeg.sh
RUN sh /usr/local/bin/ffmpeg.sh "$FFMPEG" "$FFMPEG_SHA256" /opt/ffmpeg native
# The source of python-soxr with libsoxr (LGPL), which the core ships compiled: offered beside it.
ARG SOXR=1.2.0
ARG SOXR_SHA256=e48aa895fe907029c83b0c3b3e711514d99fc70caf5cb30e85f932b797fefeef
RUN mkdir -p /opt/sources && curl -fsSL -o "/opt/sources/soxr-$SOXR.tar.gz" \
        "https://files.pythonhosted.org/packages/source/s/soxr/soxr-$SOXR.tar.gz" \
    && echo "$SOXR_SHA256  /opt/sources/soxr-$SOXR.tar.gz" | sha256sum -c -
# Python for the core: a build that runs on any Linux.
COPY --from=ghcr.io/astral-sh/uv:0.9.18 /uv /usr/local/bin/uv
RUN UV_PYTHON_INSTALL_DIR=/opt/python uv python install 3.12 && ln -s /opt/python/cpython-3.12*/ /opt/python3.12
ENV RUSTUP_HOME=/usr/local/rustup CARGO_HOME=/usr/local/cargo PATH=/usr/local/cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
RUN curl -fsSL https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain 1.100.1
ARG BINSTALL=1.26.2
RUN curl -fsSL "https://github.com/cargo-bins/cargo-binstall/releases/download/v${BINSTALL}/cargo-binstall-x86_64-unknown-linux-musl.tgz" \
        | tar xz -C /usr/local/cargo/bin \
    && cargo binstall --no-confirm --locked tauri-cli@2.13.0 cargo-about@0.9.3
