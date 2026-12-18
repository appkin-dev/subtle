# Tauri's command line, for signing what the app updates itself with (release.sh). Nothing is
# installed on the build machine itself.
#   docker build -f packaging/build.Dockerfile -t subtle-build packaging
FROM rust:1-trixie

ARG BINSTALL=1.26.2
RUN curl -fsSL "https://github.com/cargo-bins/cargo-binstall/releases/download/v${BINSTALL}/cargo-binstall-x86_64-unknown-linux-musl.tgz" \
        | tar xz -C /usr/local/cargo/bin \
    && cargo binstall --no-confirm --locked tauri-cli@2.13.0
