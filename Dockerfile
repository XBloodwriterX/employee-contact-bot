# syntax=docker/dockerfile:1

FROM rust:1-bookworm AS builder

WORKDIR /build

RUN apt-get update \
    && apt-get install -y --no-install-recommends libsqlite3-dev pkg-config \
    && rm -rf /var/lib/apt/lists/*

# Cache dependency compilation separately from application source changes.
COPY Cargo.toml Cargo.lock ./
RUN mkdir -p src \
    && printf 'fn main() {}\n' > src/main.rs \
    && touch src/lib.rs \
    && cargo build --release --locked \
    && rm -rf src \
        target/release/.fingerprint/employee-contact-bot-* \
        target/release/deps/*employee_contact_bot* \
        target/release/employee-contact-bot* \
        target/release/libemployee_contact_bot*

COPY src ./src
RUN cargo build --release --locked \
    && strip target/release/employee-contact-bot

FROM debian:bookworm-slim AS runtime

RUN apt-get update \
    && apt-get install -y --no-install-recommends libsqlite3-0 ca-certificates curl \
    && rm -rf /var/lib/apt/lists/*

RUN groupadd --system app \
    && useradd --system --gid app --home-dir /app --no-create-home app

WORKDIR /app

RUN mkdir -p /app/data \
    && chown -R app:app /app

COPY --from=builder /build/target/release/employee-contact-bot /usr/local/bin/employee-contact-bot

ENV HOST=0.0.0.0 \
    PORT=7878 \
    DB_PATH=/app/data/directory.db \
    RUST_LOG=employee_contact_bot=info,axum=info,teloxide=info

EXPOSE 7878

VOLUME ["/app/data"]

USER app

HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
    CMD curl -fsS "http://127.0.0.1:${PORT}/health" || exit 1

ENTRYPOINT ["/usr/local/bin/employee-contact-bot"]
