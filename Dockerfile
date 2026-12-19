# Multi-stage production Dockerfile for Rust AutoRename-RS (Zero Python Runtime)
# Rust release binary compiles and passes offline tests on host; Docker image build/runtime unverified locally.

# ---------------------------------------------------------------------------
# Stage 1: Builder (Compiles native Rust release binary)
# ---------------------------------------------------------------------------
FROM rust:slim-bookworm AS builder

WORKDIR /build

RUN apt-get update && \
    apt-get install -y --no-install-recommends \
    build-essential \
    pkg-config \
    libssl-dev \
    && rm -rf /var/lib/apt/lists/*

COPY Cargo.toml Cargo.lock* ./
COPY src ./src

RUN cargo build --release --locked

# ---------------------------------------------------------------------------
# Stage 2: Minimal Runtime Image (Zero Python)
# ---------------------------------------------------------------------------
FROM debian:bookworm-slim

ENV RUST_LOG=info \
    PORT=8000 \
    WEBHOOK_PORT=8000 \
    WEBHOOK=true \
    DOWNLOAD_ENGINE=parallel \
    PDFIUM_DYNAMIC_LIB_PATH=/usr/local/lib/libpdfium.so

WORKDIR /app

# Native media/archive/PDF runtime tools:
# - ffmpeg/ffprobe: Audio/video probing, metadata tagging, subtitles, spoilers, samples
# - libarchive-tools: `bsdtar` for CBR/RAR archive extraction
# - curl & ca-certificates: TLS + Koyeb/Docker health checks
RUN apt-get update && \
    apt-get install -y --no-install-recommends \
    ffmpeg \
    libarchive-tools \
    poppler-utils \
    qpdf \
    ca-certificates \
    curl \
    && apt-get clean \
    && rm -rf /var/lib/apt/lists/* /tmp/* /var/tmp/*

# Note: PDF page rendering (`pdfium-render` / `libpdfium.so`) is not yet linked in Cargo.toml;
# if enabled in a future step, mount or copy `libpdfium.so` into `/usr/local/lib/libpdfium.so`.

RUN useradd -m -u 1000 botuser && \
    mkdir -p /app/logs /app/downloads /app/thumbs /app/temp /app/web && \
    chown -R botuser:botuser /app

COPY --from=builder --chown=botuser:botuser /build/target/release/autorename-rs /usr/local/bin/autorename-rs
# Copy web gateway static assets (index.html, style.css, script.js)
# COPY --chown=botuser:botuser ../web /app/web

USER botuser

EXPOSE 8000

HEALTHCHECK --interval=30s --timeout=10s --start-period=20s --retries=3 \
    CMD sh -c 'curl -fsS "http://127.0.0.1:${PORT:-${WEBHOOK_PORT:-8000}}/health" || exit 1'

CMD ["/usr/local/bin/autorename-rs"]
