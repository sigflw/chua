
FROM mcr.microsoft.com/devcontainers/rust:1-trixie

RUN apt-get update && apt-get install -y --no-install-recommends \
    build-essential \
    pkg-config \
    clang \
    libclang-dev \
    cmake \
    gdb \
    lldb \
    && rm -rf /var/lib/apt/lists/*

RUN rustup component add rustfmt clippy rust-analyzer
