# syntax=docker/dockerfile:1

# Keep the container builder on current stable Rust: the locked dependency
# graph includes crates using Cargo's stabilized 2024-edition support.
FROM rust:bookworm AS builder
WORKDIR /app

# Copy manifests first so dependency compilation can be cached by Docker.
COPY Cargo.toml Cargo.lock ./
COPY crates/sandbox-common/Cargo.toml crates/sandbox-common/Cargo.toml
COPY crates/sandbox-core/Cargo.toml crates/sandbox-core/Cargo.toml
COPY crates/sandbox-runtime/Cargo.toml crates/sandbox-runtime/Cargo.toml
COPY crates/sandbox-api/Cargo.toml crates/sandbox-api/Cargo.toml
COPY crates/sandbox-agent/Cargo.toml crates/sandbox-agent/Cargo.toml
COPY crates/sandbox-cli/Cargo.toml crates/sandbox-cli/Cargo.toml
COPY crates/sandbox-supervisor/Cargo.toml crates/sandbox-supervisor/Cargo.toml
COPY crates/sandbox-wasm-helper/Cargo.toml crates/sandbox-wasm-helper/Cargo.toml
COPY crates/sandbox-js-helper/Cargo.toml crates/sandbox-js-helper/Cargo.toml
COPY crates/sandbox-mcp/Cargo.toml crates/sandbox-mcp/Cargo.toml
COPY src src
COPY crates crates

RUN cargo build -p sandbox-api --bin cortexenv-server --release \
    && cargo build -p sandbox-cli --bin cortexenv --release \
    && cargo build -p sandbox-supervisor --release \
    && cargo build -p sandbox-wasm-helper --release \
    && cargo build -p sandbox-js-helper --release \
    && cargo build -p sandbox-mcp --release

FROM debian:bookworm-slim AS runtime
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates wget python3-minimal \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --create-home --uid 10001 cortexenv

COPY --from=builder /app/target/release/cortexenv-server /usr/local/bin/cortexenv-server
# The CLI ships in the image so worker pods can run
# `cortexenv worker --data-dir /data` (Phase 29 multi-node pool)
# from the same image as the API server.
COPY --from=builder /app/target/release/cortexenv /usr/local/bin/cortexenv
COPY --from=builder /app/target/release/cortexenv-supervisor /usr/local/bin/cortexenv-supervisor
# The supervised runtimes resolve their helper binaries next to the
# supervisor (or via CORTEXENV_WASM_HELPER / CORTEXENV_JS_HELPER); the
# image must ship them, or restricted-mode WASM/JavaScript fail closed.
COPY --from=builder /app/target/release/cortexenv-wasm-helper /usr/local/bin/cortexenv-wasm-helper
COPY --from=builder /app/target/release/cortexenv-js-helper /usr/local/bin/cortexenv-js-helper
# The MCP stdio server is a client of the HTTP API; shipping it in the
# image lets MCP clients run it next to the server.
COPY --from=builder /app/target/release/cortexenv-mcp /usr/local/bin/cortexenv-mcp

USER cortexenv
ENV CORTEXENV_BIND=0.0.0.0:8080
EXPOSE 8080

HEALTHCHECK --interval=10s --timeout=3s --start-period=10s --retries=3 \
    CMD wget --quiet --tries=1 --spider http://127.0.0.1:8080/health || exit 1

ENTRYPOINT ["/usr/local/bin/cortexenv-server"]
