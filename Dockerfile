# syntax=docker/dockerfile:1

FROM rust:1-slim-bookworm AS builder
WORKDIR /app

# Install build deps only if your crates need native headers (e.g., openssl/sqlite)
RUN apt-get update && apt-get install -y --no-install-recommends \
    pkg-config \
    libssl-dev \
    ca-certificates \
    && rm -rf /var/lib/apt/lists/*

# Cache dependencies first
COPY Cargo.toml Cargo.lock ./
RUN mkdir src && printf 'fn main() {}\n' > src/main.rs
RUN cargo build --release --locked
RUN rm -rf src

# Build the actual binary
COPY src ./src
RUN touch src/main.rs && cargo build --release --locked

# --- Runtime ---
FROM debian:bookworm-slim AS runtime
RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates \
    && rm -rf /var/lib/apt/lists/*

RUN useradd -r -u 10001 -g nogroup appuser
WORKDIR /app

COPY --from=builder /app/target/release/ankimon-api /usr/local/bin/ankimon-api

ENV RUST_LOG=info
ENV BIND_ADDR=0.0.0.0:8080
EXPOSE 8080

USER appuser
CMD ["ankimon-api"]
