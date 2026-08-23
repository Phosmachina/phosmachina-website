# syntax=docker/dockerfile:1
# Multi-stage (spec §11): assets (bun) → chef plan → release build (embeds
# dist) → slim runtime carrying bun + media-gen + sharp (decision 20).

FROM oven/bun:1 AS assets
WORKDIR /app
COPY frontend/package.json frontend/bun.lock ./frontend/
COPY tools/package.json tools/bun.lock ./tools/
RUN cd frontend && bun install --frozen-lockfile && cd ../tools && bun install --frozen-lockfile
COPY frontend ./frontend
COPY tools ./tools
RUN cd frontend && bun run build

# All stages align on trixie (glibc 2.41): cargo-chef's pinned tag defaults to
# trixie, oven/bun:1 is trixie-based, and the runtime must not be older than
# the build stages (a bookworm runtime, glibc 2.36, cannot load a trixie-built
# binary). sharp's prebuilt binaries target old glibc floors — newer runtime
# glibc runs them fine.
FROM lukemathwalker/cargo-chef:latest-rust-1.97 AS chef
WORKDIR /app

FROM chef AS plan
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
RUN cargo chef prepare --recipe-path recipe.json

FROM chef AS build
WORKDIR /app
COPY --from=plan /app/recipe.json recipe.json
# .dockerignore excludes target/ — cook caches deps in the image layer
RUN cargo chef cook --release --recipe-path recipe.json
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
# dist BEFORE the binary build: rust-embed bakes it into the release binary
COPY --from=assets /app/frontend/dist ./frontend/dist
RUN cargo build --release -p phos-web

FROM debian:trixie-slim AS runtime
RUN useradd --system --uid 1000 phos
COPY --from=build /app/target/release/phos-web /usr/local/bin/phos-web
COPY --from=oven/bun:1 /usr/local/bin/bun /usr/local/bin/bun
COPY tools/media-gen.ts /app/tools/media-gen.ts
COPY tools/package.json /app/tools/package.json
COPY --from=assets /app/tools/node_modules /app/tools/node_modules
# Host checkouts can carry 0660 files and COPY preserves mode — the non-root
# runtime user must be able to read the tool + its deps.
RUN chmod -R a+rX /app/tools
WORKDIR /app
USER phos
ENV PHOS_BIND=0.0.0.0:3000 \
    MEDIA_GEN_BUN=/usr/local/bin/bun \
    MEDIA_GEN_TOOL=/app/tools/media-gen.ts
EXPOSE 3000
HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
  CMD ["/usr/local/bin/bun", "-e", "fetch('http://127.0.0.1:3000/healthz').then(r=>process.exit(r.ok?0:1)).catch(()=>process.exit(1))"]
ENTRYPOINT ["/usr/local/bin/phos-web"]
