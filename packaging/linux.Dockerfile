# Builds Subtle for Linux. On the oldest system it is to run on: what is built on a newer one
# asks for that one's libc.
#   docker build -f packaging/linux.Dockerfile -t subtle-build-linux packaging
FROM ubuntu:22.04

# The window (WebKitGTK), sound (ALSA's headers for cpal), the speech engine (CMake, and
# Vulkan's loader for its GPU backend).
RUN apt-get update && apt-get install -y --no-install-recommends \
        build-essential ca-certificates cmake curl file patchelf pkg-config xdg-utils xz-utils git \
        libwebkit2gtk-4.1-dev libayatana-appindicator3-dev librsvg2-dev libxdo-dev libssl-dev \
        libasound2-dev libvulkan-dev \
    && rm -rf /var/lib/apt/lists/*
# Vulkan's and SPIR-V's headers and the shader compiler (glslc) as ggml's Vulkan backend needs
# them: 22.04 has no glslc and older headers. From LunarG's SDK, those only; the loader stays
# Ubuntu's, which is what Subtle links against.
ARG VULKAN_SDK_VERSION=1.4.370.0
ARG VULKAN_SDK_SHA256=bb620dd5874ca198e07aebaff9a5824af6dc15074927dc93c43dc525bf42fdc4
RUN curl -fsSL -o /tmp/vulkansdk.tar.xz \
        "https://sdk.lunarg.com/sdk/download/$VULKAN_SDK_VERSION/linux/vulkansdk-linux-x86_64-$VULKAN_SDK_VERSION.tar.xz" \
    && echo "$VULKAN_SDK_SHA256  /tmp/vulkansdk.tar.xz" | sha256sum -c - \
    && tar -xJf /tmp/vulkansdk.tar.xz -C /tmp "$VULKAN_SDK_VERSION/x86_64/include" "$VULKAN_SDK_VERSION/x86_64/bin/glslc" \
        "$VULKAN_SDK_VERSION/x86_64/share/cmake/SPIRV-Headers" \
    && cp /tmp/$VULKAN_SDK_VERSION/x86_64/bin/glslc /usr/local/bin/ \
    && cp -r /tmp/$VULKAN_SDK_VERSION/x86_64/include/vulkan /tmp/$VULKAN_SDK_VERSION/x86_64/include/vk_video \
        /tmp/$VULKAN_SDK_VERSION/x86_64/include/spirv /usr/local/include/ \
    && mkdir -p /usr/local/share/cmake && cp -r /tmp/$VULKAN_SDK_VERSION/x86_64/share/cmake/SPIRV-Headers /usr/local/share/cmake/ \
    && rm -rf /tmp/vulkansdk.tar.xz /tmp/$VULKAN_SDK_VERSION && glslc --version
ENV RUSTUP_HOME=/usr/local/rustup CARGO_HOME=/usr/local/cargo PATH=/usr/local/cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
RUN curl -fsSL https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain 1.100.1
ARG BINSTALL=1.26.2
RUN curl -fsSL "https://github.com/cargo-bins/cargo-binstall/releases/download/v${BINSTALL}/cargo-binstall-x86_64-unknown-linux-musl.tgz" \
        | tar xz -C /usr/local/cargo/bin \
    && cargo binstall --no-confirm --locked tauri-cli@2.13.0 cargo-about@0.9.3
