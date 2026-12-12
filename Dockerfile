FROM node:22-slim AS frontend-build

WORKDIR /frontend
COPY frontend/package.json frontend/package-lock.json ./
RUN npm ci
COPY frontend/ ./
RUN npm run build

FROM rust:1-slim-bookworm AS backend-build

WORKDIR /build/backend
COPY backend/ ./
RUN cargo build --release --locked --bin nami-server --bin nami-curate-factors

FROM debian:bookworm-slim

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --gid 10001 --system appuser \
    && useradd --uid 10001 --gid 10001 --system --no-create-home --shell /usr/sbin/nologin appuser

WORKDIR /app

COPY --from=backend-build /build/backend/target/release/nami-server /usr/local/bin/nami-server
COPY --from=backend-build /build/backend/target/release/nami-curate-factors /usr/local/bin/nami-curate-factors
COPY data/ ./data/
COPY docs/methodology*.md ./docs/
COPY --from=frontend-build /frontend/dist ./frontend/dist

USER 10001:10001
EXPOSE 8080

# Run the compiled Rust binary directly as PID 1 so Cloud Run's SIGTERM triggers
# graceful shutdown and active SSE stream draining cleanly.
CMD ["/usr/local/bin/nami-server"]
