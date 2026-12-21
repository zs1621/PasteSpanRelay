FROM rust:1.99.1-bookworm AS builder
WORKDIR /build
COPY Cargo.toml Cargo.lock ./
COPY src ./src
COPY admin ./admin
COPY tests ./tests
RUN cargo build --release --locked

FROM debian:bookworm-slim
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --uid 10001 --home-dir /nonexistent --shell /usr/sbin/nologin pastespan \
    && mkdir -p /etc/pastespan \
    && chown 10001:10001 /etc/pastespan \
    && chmod 700 /etc/pastespan
COPY --from=builder /build/target/release/pastespan-relay /usr/local/bin/pastespan-relay
COPY config/selfhost.toml /etc/pastespan/relay.toml
RUN chown 10001:10001 /etc/pastespan/relay.toml \
    && chmod 600 /etc/pastespan/relay.toml
USER 10001:10001
EXPOSE 8080
HEALTHCHECK --interval=15s --timeout=3s --start-period=5s --retries=5 \
  CMD ["/usr/local/bin/pastespan-relay", "health", "--addr", "127.0.0.1:8080"]
ENTRYPOINT ["/usr/local/bin/pastespan-relay"]
CMD ["serve", "--config", "/etc/pastespan/relay.toml"]
