# Debian 12 / glibc 2.36 is the x86-64 Linux build baseline.
FROM rust:1.95.0-bookworm@sha256:6258907abe69656e41cd992e0b705cdcfabcbbe3db374f92ed2d47121282d4a1
RUN apt-get update && apt-get install -y --no-install-recommends \
    cmake libasound2-dev libpulse-dev libgtk-3-dev libudev-dev libxkbcommon-dev \
    binutils mingw-w64-common minisign nsis p7zip-full \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /src
