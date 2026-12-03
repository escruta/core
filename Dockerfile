FROM rust:1-slim-bookworm AS builder
WORKDIR /app

# Cache dependency compilation
COPY Cargo.toml Cargo.lock ./
RUN mkdir -p src && \
    echo "fn main() {}" > src/main.rs && \
    touch src/lib.rs && \
    cargo build --release --locked && \
    rm -rf src

# Build the stateless serverless binary
COPY migrations/ migrations/
COPY src/ src/
RUN touch src/lib.rs src/main.rs && \
    cargo build --release --locked

FROM debian:bookworm-slim AS runtime
WORKDIR /application

RUN apt-get update && \
    apt-get install -y --no-install-recommends ca-certificates && \
    rm -rf /var/lib/apt/lists/* && \
    useradd --system --uid 1001 --create-home appuser

COPY --from=builder /app/target/release/escruta-core /application/escruta-core
RUN chown -R appuser:appuser /application

ENV ESCRUTA_PORT=8080
ENV ESCRUTA_LOG_FORMAT=json

USER appuser
EXPOSE 8080
ENTRYPOINT ["/application/escruta-core"]
