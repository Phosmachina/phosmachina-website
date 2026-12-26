#!/usr/bin/env bash
# The Forgejo runner supplies Git, Rust, rustfmt, Clippy, Bun and curl.
set -euo pipefail
cd "$(dirname "$0")/.."

case "${1:-}" in
  "")
    rustc --version
    bun --version
    cargo fmt --all --check
    (cd frontend && bun install --frozen-lockfile && bun run --bun build)
    (cd tools && bun install --frozen-lockfile)

    # The Rust asset tests can return early on a fresh checkout. Require both
    # fingerprinted files before compiling the application.
    shopt -s nullglob
    for ext in css js; do
      entries=(frontend/dist/static/main-*."$ext")
      if (( ${#entries[@]} != 1 )) || [[ ! -s ${entries[0]} ]]; then
        echo "Expected one non-empty fingerprinted $ext entry" >&2
        exit 1
      fi
    done

    cargo check --workspace --locked
    cargo clippy --workspace --all-targets --locked
    cargo build --workspace --locked
    cargo test --workspace --locked
    (cd frontend && bun run test)
    (cd tools && bun test)
    bun test scripts/check-image-assets.test.ts scripts/review-checks.test.ts
    ;;
  --integration)
    # The job owns this disposable service. Never inherit a developer database.
    export DATABASE_URL=postgres://phos:password@postgres:5432/phosmachina_test
    cargo run --locked -q -p phos-web -- --migrate-only
    cargo test --workspace --locked -- --ignored --test-threads=1 \
      --skip kroki::kroki_tests::live_kroki_renders_mermaid_svg
    PHOS_E2E_DB_HOST=postgres PHOS_E2E_DB_PORT=5432 PHOS_E2E_CHECK_ASSETS=1 \
      bash scripts/e2e.sh
    ;;
  *)
    echo "usage: bash ci/check.sh [--integration]" >&2
    exit 2
    ;;
esac
