set dotenv-load

default:
    @just --list

# Start backing services (add --profile diagrams for kroki)
dev-infra *ARGS:
    docker compose {{ARGS}} up -d

down:
    docker compose down

# One ingestion pass over CONTENT_DIR (migrations applied first)
ingest:
    cargo run -q -p phos-web -- --ingest-only

# Bulk-generate image variants for the whole content tree (spec §10)
media-build *ARGS:
    cd tools && PATH="/home/michel/.bun/bin:$PATH" /home/michel/.bun/bin/bun run media-gen.ts --content ../"${CONTENT_DIR:-content}" --media-root ../"${MEDIA_DIR:-media}" {{ARGS}}

# Drop & recreate both DBs, then apply migrations + reingest main DB (spec §10)
db-reset:
    docker compose exec -T postgres psql -U phos -d postgres \
        -c "DROP DATABASE IF EXISTS phosmachina_test;" \
        -c "DROP DATABASE IF EXISTS phosmachina;" \
        -c "CREATE DATABASE phosmachina;" \
        -c "CREATE DATABASE phosmachina_test;"
    DATABASE_URL=postgres://phos:password@localhost:5432/phosmachina cargo run -q -p phos-web -- --migrate-only
    DATABASE_URL=postgres://phos:password@localhost:5432/phosmachina_test cargo run -q -p phos-web -- --migrate-only
    @if [ -d "${CONTENT_DIR:-content}" ]; then \
        DATABASE_URL=postgres://phos:password@localhost:5432/phosmachina cargo run -q -p phos-web -- --ingest-only; \
    else \
        echo "db-reset: no ${CONTENT_DIR:-content}/ dir — skipped ingest (fresh clone)"; \
    fi

check:
    cargo check --workspace

# Full test suite: Rust workspace + frontend + tools + review checks (Docker-free)
test: test-rust test-frontend test-tools test-smoke-assets test-review-checks

test-rust:
    cargo test --workspace

# bun lives off the non-interactive PATH on this host (see build-assets)
test-frontend:
    cd frontend && PATH="/home/michel/.bun/bin:$PATH" /home/michel/.bun/bin/bun run test

test-tools:
    cd tools && PATH="/home/michel/.bun/bin:$PATH" /home/michel/.bun/bin/bun test

test-smoke-assets:
    PATH="/home/michel/.bun/bin:$PATH" bun test scripts/check-image-assets.test.ts

test-review-checks:
    PATH="/home/michel/.bun/bin:$PATH" bun test scripts/review-checks.test.ts

# End-to-end: real server + test DB + temp content/media (needs dev-infra + db-reset)
e2e:
    PATH="/home/michel/.bun/bin:$PATH" bash scripts/e2e.sh

# Build the production image (spec §11)
image:
    docker build -t phosmachina:dev .

# Run the image against a throwaway postgres and verify pages + media
image-smoke: image
    PATH="/home/michel/.bun/bin:$PATH" bash scripts/image-smoke.sh

# DB-backed integration tests (requires `just dev-infra && just db-reset`)
test-integration:
    DATABASE_URL=postgres://phos:password@localhost:5432/phosmachina_test cargo test --workspace -- --ignored --test-threads=1

fmt:
    cargo fmt --all

# Run the server once
dev-rust:
    cargo run -p phos-web

# Watch mode (requires: cargo install bacon --locked)
dev-rust-watch:
    bacon run -p phos-web

# Frontend: build JS+CSS into frontend/dist/static (bun + sass)
# bun lives at an absolute path off the non-interactive PATH on this host;
# the PATH prefix is needed because package.json scripts re-invoke `bun` by name.
build-assets:
    cd frontend && PATH="/home/michel/.bun/bin:$PATH" /home/michel/.bun/bin/bun run build

# Frontend: watch mode (JS + CSS)
dev-assets:
    cd frontend && PATH="/home/michel/.bun/bin:$PATH" /home/michel/.bun/bin/bun run watch
