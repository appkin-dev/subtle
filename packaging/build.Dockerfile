# Builds Subtle's shell: the Linux .deb natively, the Windows setup.exe by
# cross-compiling (cargo-xwin + NSIS, as tauri.app/distribute/windows-installer
# describes). Nothing is installed on the build machine itself.
#   docker build -f packaging/build.Dockerfile -t subtle-build packaging
# trixie: NSIS 3.11 (bookworm's 3.08 lacks Win\\RestartManager.nsh, which Tauri's template includes).
FROM rust:1-trixie

RUN apt-get update && apt-get install -y --no-install-recommends \
        nsis lld llvm clang \
        libwebkit2gtk-4.1-dev libayatana-appindicator3-dev librsvg2-dev libxdo-dev libssl-dev \
        file patchelf \
    && rm -rf /var/lib/apt/lists/*
RUN rustup target add x86_64-pc-windows-msvc
# Prebuilt tools, pinned like hotseat's CI.
ARG BINSTALL=1.26.2
RUN curl -fsSL "https://github.com/cargo-bins/cargo-binstall/releases/download/v${BINSTALL}/cargo-binstall-x86_64-unknown-linux-musl.tgz" \
        | tar xz -C /usr/local/cargo/bin \
    && cargo binstall --no-confirm --locked tauri-cli@2.13.0 cargo-xwin
# FFmpeg for the File page: audio-only LGPL ffmpeg.exe (packaging/ffmpeg.sh), with its source.
RUN apt-get update && apt-get install -y --no-install-recommends gcc-mingw-w64-x86-64 nasm make xz-utils \
    && rm -rf /var/lib/apt/lists/*
ARG FFMPEG=9.1
ARG FFMPEG_SHA256=1a4d394ae63d190a526cd052eb4415c156b5c5e2df37efab41a7de0b8fde2433
COPY ffmpeg.sh /usr/local/bin/ffmpeg.sh
RUN sh /usr/local/bin/ffmpeg.sh "$FFMPEG" "$FFMPEG_SHA256" /opt/ffmpeg windows
# Third-party notices for the shell's Rust crates (packaging/about.toml, about.hbs).
RUN cargo binstall --no-confirm --locked cargo-about@0.9.3
# The source of python-soxr with libsoxr (LGPL), which the core ships compiled: offered beside it.
ARG SOXR=1.2.0
ARG SOXR_SHA256=e48aa895fe907029c83b0c3b3e711514d99fc70caf5cb30e85f932b797fefeef
RUN mkdir -p /opt/sources && curl -fsSL -o "/opt/sources/soxr-$SOXR.tar.gz" \
        "https://files.pythonhosted.org/packages/source/s/soxr/soxr-$SOXR.tar.gz" \
    && echo "$SOXR_SHA256  /opt/sources/soxr-$SOXR.tar.gz" | sha256sum -c -
