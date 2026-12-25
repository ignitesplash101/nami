FROM node:22-slim AS frontend-build

WORKDIR /frontend
COPY frontend/package.json frontend/package-lock.json ./
RUN npm ci --no-audit --no-fund
COPY frontend/ ./
# Skips the type check in `npm run build`. The frontend-tests step in
# cloudbuild.yaml runs it, and nothing is published unless that passes.
RUN npx vite build

FROM rust:1.100.1-slim-bookworm AS backend-dependencies

WORKDIR /build/backend

# Cache external Rust dependency compilation in a dedicated Docker layer so
# edits under backend/crates/*/src/ reuse prebuilt crates from Cargo.lock.
# CI keeps this stage in the registry between runs.
COPY backend/Cargo.toml backend/Cargo.lock backend/rust-toolchain.toml ./
COPY backend/crates/nami-core/Cargo.toml crates/nami-core/Cargo.toml
COPY backend/crates/nami-math/Cargo.toml crates/nami-math/Cargo.toml
COPY backend/crates/nami-data/Cargo.toml crates/nami-data/Cargo.toml
COPY backend/crates/nami-llm/Cargo.toml crates/nami-llm/Cargo.toml
COPY backend/crates/nami-analysis/Cargo.toml crates/nami-analysis/Cargo.toml
COPY backend/crates/nami-curator/Cargo.toml crates/nami-curator/Cargo.toml
COPY backend/crates/nami-server/Cargo.toml crates/nami-server/Cargo.toml
RUN mkdir -p \
      crates/nami-core/src \
      crates/nami-math/src \
      crates/nami-data/src \
      crates/nami-llm/src \
      crates/nami-analysis/src \
      crates/nami-curator/src/bin \
      crates/nami-server/src \
    && for d in nami-core nami-math nami-data nami-llm nami-analysis nami-curator nami-server; do \
         printf 'pub fn _stub() {}\n' > "crates/${d}/src/lib.rs"; \
       done \
    && printf 'fn main() {}\n' > crates/nami-curator/src/main.rs \
    && printf 'fn main() {}\n' > crates/nami-curator/src/bin/nami_eval.rs \
    && printf 'fn main() {}\n' > crates/nami-server/src/main.rs \
    && cargo build --release --locked --bin nami-server --bin nami-curate-factors \
    && rm -rf crates/*/src

FROM backend-dependencies AS backend-build

COPY backend/ ./
RUN touch crates/*/src/lib.rs crates/nami-curator/src/main.rs crates/nami-server/src/main.rs \
    && cargo build --release --locked --bin nami-server --bin nami-curate-factors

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
