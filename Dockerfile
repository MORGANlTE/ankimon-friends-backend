# syntax=docker/dockerfile:1

FROM rust:1-slim-bookworm AS builder
WORKDIR /app

# Cache dependencies first
COPY Cargo.toml Cargo.lock ./
RUN mkdir src \
    && printf 'pub fn _stub() {}\n' > src/lib.rs \
    && printf 'fn main() {}\n' > src/main.rs
RUN cargo build --release --locked
RUN rm -rf src

# Build the actual binary (migrations are embedded at compile time by sqlx::migrate!)
COPY migrations ./migrations
COPY src ./src
RUN touch src/lib.rs src/main.rs && cargo build --release --locked

# --- Runtime ---
FROM debian:bookworm-slim AS runtime
RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates \
    curl \
    && rm -rf /var/lib/apt/lists/*

RUN useradd -r -u 10001 -g nogroup appuser
WORKDIR /app

COPY --from=builder /app/target/release/ankimon-api /usr/local/bin/ankimon-api

ENV RUST_LOG=info
ENV BIND_ADDR=0.0.0.0:8080
EXPOSE 8080

USER appuser
HEALTHCHECK --interval=30s --timeout=3s --start-period=10s --retries=3 \
    CMD curl -fsS http://127.0.0.1:8080/health || exit 1

CMD ["ankimon-api"]
