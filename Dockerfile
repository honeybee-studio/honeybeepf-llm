FROM --platform=$BUILDPLATFORM rustlang/rust:nightly-trixie@sha256:56c3170cf8a4feaf0d641cff64b43c609ca425c58260041d5cb8bbe6a83ebff3 AS chef

ENV RUSTUP_HOME=/usr/local/rustup \
    CARGO_HOME=/usr/local/cargo \
    PATH=/usr/local/cargo/bin:$PATH \
    RUSTUP_TOOLCHAIN=nightly-x86_64-unknown-linux-gnu

RUN --mount=type=cache,target=/var/cache/apt,sharing=locked \
    --mount=type=cache,target=/var/lib/apt/lists,sharing=locked \
    apt-get update && apt-get install -y --no-install-recommends \
    clang llvm libelf-dev pkg-config build-essential \
    libclang-dev llvm-dev zlib1g-dev \
    gcc-aarch64-linux-gnu \
    libc6-dev-arm64-cross

RUN rustup component add rust-src

RUN --mount=type=cache,target=/usr/local/cargo/registry,sharing=locked \
    # NOTE: bpf-linker is pinned to 0.9.15 for compatibility with the current Rust nightly
    # and eBPF toolchain. If updating Rust or related dependencies, verify newer bpf-linker
    # versions work before changing this pin.
    cargo install bpf-linker --version 0.9.15 --locked && \
    cargo install cargo-chef --version 0.1.78 --locked

WORKDIR /app/honeybeepf-llm

FROM chef AS planner
COPY . /app
WORKDIR /app/honeybeepf-llm
RUN cargo chef prepare --recipe-path recipe.json

FROM chef AS builder
ARG TARGETARCH
WORKDIR /app/honeybeepf-llm

COPY --from=planner /app/honeybeepf-llm/recipe.json recipe.json

RUN case ${TARGETARCH} in \
    "amd64") rustup target add x86_64-unknown-linux-gnu ;; \
    "arm64") rustup target add aarch64-unknown-linux-gnu ;; \
    esac

# Mounts are per arch so amd64 and arm64 build in parallel. The registry is not shared because
# cargo's package cache lock lives in CARGO_HOME, outside the mount.
RUN --mount=type=cache,id=cargo-registry-${TARGETARCH},target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,id=target-${TARGETARCH},target=/app/honeybeepf-llm/target,sharing=locked \
    export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc && \
    TARGET_TRIPLE=$(case ${TARGETARCH} in "amd64") echo "x86_64-unknown-linux-gnu" ;; "arm64") echo "aarch64-unknown-linux-gnu" ;; esac) && \
    cargo chef cook --release --locked --features k8s --recipe-path recipe.json --package honeybeepf-llm --target $TARGET_TRIPLE

COPY . /app

# build.rs builds the eBPF object into target/ebpf.
RUN --mount=type=cache,id=cargo-registry-${TARGETARCH},target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,id=target-${TARGETARCH},target=/app/honeybeepf-llm/target,sharing=locked \
    export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc && \
    TARGET_TRIPLE=$(case ${TARGETARCH} in "amd64") echo "x86_64-unknown-linux-gnu" ;; "arm64") echo "aarch64-unknown-linux-gnu" ;; esac) && \
    cargo build --release --locked --features k8s --package honeybeepf-llm --target $TARGET_TRIPLE && \
    cp target/$TARGET_TRIPLE/release/honeybeepf-llm /app/honeybeepf-llm-bin

# The agent links only glibc, libm and libgcc_s. This image holds those and CA certificates, rebuilt daily: no shell,
# package manager, libstdc++ or OpenSSL. It defaults to uid 65532; the agent's capabilities need uid 0, as before.
FROM cgr.dev/chainguard/glibc-dynamic@sha256:92f18a7d6956f570a5ebe603c65a7d44ed936f25bed1e392456fbeb74a5ab53a AS runtime
USER 0:0
WORKDIR /app
COPY --from=builder /app/honeybeepf-llm-bin /usr/local/bin/honeybeepf-llm

ENTRYPOINT ["/usr/local/bin/honeybeepf-llm"]