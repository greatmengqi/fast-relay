# syntax=docker/dockerfile:1

FROM rust:1.96-bookworm AS builder
WORKDIR /src
RUN apt-get update \
    && apt-get install -y --no-install-recommends cmake pkg-config \
    && rm -rf /var/lib/apt/lists/*
COPY Cargo.toml Cargo.lock rust-toolchain.toml ./
COPY crates ./crates
RUN cargo build --release --locked -p relay-cli --bin fast-relay

FROM debian:bookworm-slim AS runtime
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --gid 10001 fast-relay \
    && useradd --uid 10001 --gid 10001 --no-create-home --home-dir /nonexistent --shell /usr/sbin/nologin fast-relay \
    && mkdir -p /etc/fast-relay /var/lib/fast-relay \
    && chown -R fast-relay:fast-relay /var/lib/fast-relay
COPY --from=builder /src/target/release/fast-relay /usr/local/bin/fast-relay
USER 10001:10001
ENV FAST_RELAY_LISTEN_ADDR=0.0.0.0:8080 \
    FAST_RELAY_DATA_DIR=/var/lib/fast-relay
EXPOSE 8080
HEALTHCHECK --interval=30s --timeout=3s --start-period=10s --retries=3 \
    CMD curl -fsS http://127.0.0.1:8080/healthz || exit 1
ENTRYPOINT ["/usr/local/bin/fast-relay"]
CMD ["serve"]
