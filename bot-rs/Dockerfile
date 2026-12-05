# syntax=docker/dockerfile:1
# bot-rs: the Laravel for Rust bot. Built in CI (never on the VPS), same blue/green compose as bot/.

FROM rust:1.100-slim-trixie AS build
# cmake + a C compiler build libopus (songbird's Opus, opus2 -> libopus_sys "static"); libssl-dev:
# Reddit's client speaks TLS through OpenSSL (native-tls), as the Node bot's fetch did
RUN apt-get update && apt-get install -y --no-install-recommends cmake build-essential pkg-config libssl-dev \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /app
# 1. dependencies only, cached as a layer until Cargo.toml/Cargo.lock change
COPY Cargo.toml Cargo.lock build.rs ./
COPY .cargo .cargo
RUN mkdir -p src database/migrations database/schema \
    && echo 'fn main() {}' > src/main.rs && echo '' > src/lib.rs \
    && cargo build --release --locked \
    && cargo clean --release -p bot-rs \
    && rm -rf src
# 2. the app. "cargo clean -p" above, not rm patterns: they depend on cargo's target layout, which
# changed, and a missed one shipped the empty placeholder binary once. The size check makes sure
# that can't happen silently again.
COPY src src
COPY database database
RUN cargo build --release --locked && strip target/release/bot-rs \
    && size=$(stat -c %s target/release/bot-rs) && echo "bot-rs: $size bytes" \
    && if [ "$size" -lt 5000000 ]; then echo "bot-rs is only $size bytes: the placeholder, not the app"; exit 1; fi

FROM debian:trixie-slim
# ca-certificates: twilight/reqwest use rustls with the system's roots, and OpenSSL (libssl3t64,
# Reddit's client) reads them too
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates libssl3t64 \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --uid 10001 bot
WORKDIR /app
COPY --from=build /app/target/release/bot-rs /app/bot-rs
ARG REVISION=dev
ENV REVISION=$REVISION \
    APP_ENV=production \
    APP_DEBUG=false \
    LOG_CHANNEL=stderr \
    SERVER_HOST=0.0.0.0 \
    SERVER_PORT=3000 \
    SERVER_SHUTDOWN_TIMEOUT=35 \
    CACHE_STORE=database \
    QUEUE_CONNECTION=database
LABEL org.opencontainers.image.source=https://github.com/ViliusVZ/meme-bot
USER bot
EXPOSE 3000
# no wget/curl in the image: bash's /dev/tcp is enough for one GET
HEALTHCHECK --interval=5s --timeout=3s --start-period=20s --retries=3 \
  CMD bash -c 'exec 3<>/dev/tcp/127.0.0.1/3000 && printf "GET /health HTTP/1.0\r\n\r\n" >&3 && head -1 <&3 | grep -q " 200 "'
CMD ["/app/bot-rs"]
