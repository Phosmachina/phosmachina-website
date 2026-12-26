#!/usr/bin/env bash
# End-to-end verification over a real server (B3 capstone, extended for
# plan C: media pipeline). Requires a disposable phosmachina_test database,
# cargo and bun. The server migrates the DB and reconciles temporary fixtures.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BUN="${BUN:-bun}"
DB_HOST="${PHOS_E2E_DB_HOST:-localhost}"
[[ "$DB_HOST" =~ ^[a-zA-Z0-9.-]+$ ]] || { echo "Invalid PHOS_E2E_DB_HOST" >&2; exit 2; }
DB_PORT="${PHOS_E2E_DB_PORT:-5432}"
[[ "$DB_PORT" =~ ^[0-9]+$ ]] || { echo "Invalid PHOS_E2E_DB_PORT" >&2; exit 2; }
DB_URL="postgres://phos:password@$DB_HOST:$DB_PORT/phosmachina_test"
PORT=3999
BASE="http://127.0.0.1:$PORT"

WORK="$(mktemp -d /tmp/phos-e2e.XXXXXX)"   # /tmp: no spaces in paths
CONTENT="$WORK/content"; MEDIA="$WORK/media"
SERVER_PID=""
cleanup() {
  [ -n "$SERVER_PID" ] && kill "$SERVER_PID" 2>/dev/null || true
  rm -rf "$WORK"
}
trap cleanup EXIT

fail() { echo "E2E FAIL: $*" >&2; exit 1; }
ok()   { echo "ok: $*"; }
poll_until() { # poll_until <max-seconds> <desc> <cmd...>
  local n="$1" desc="$2"; shift 2
  for _ in $(seq 1 "$n"); do if "$@" >/dev/null 2>&1; then return 0; fi; sleep 1; done
  echo "Timed out waiting for $desc" >&2
  return 1
}
code() { curl -s -o /dev/null -w '%{http_code}' "$1"; }
# gone <url>: 404 predicate as a helper — "$(code ...)" inline in a poll_until
# argument list would be expanded ONCE (bash command substitution happens at
# invocation), freezing the pre-sweep 200 and deadlocking the poll.
gone() { [ "$(code "$1")" = "404" ]; }
dirempty() { [ -d "$1" ] && [ -z "$(ls -A "$1" 2>/dev/null)" ]; }

# --- fixtures ---------------------------------------------------------------
"$BUN" "$ROOT/tools/fixture.ts" "$WORK/pic.png" 2000 1000
mkdir -p "$CONTENT/blog/post-fr/assets" "$CONTENT/blog/bilingue/assets" "$CONTENT/blog/feed.xml"
cp "$WORK/pic.png" "$CONTENT/blog/post-fr/assets/pic.png"
cp "$WORK/pic.png" "$CONTENT/blog/bilingue/assets/pic.png"
cat > "$CONTENT/blog/post-fr/index.md" <<'EOF'
+++
title = "Billet image"
lang = "fr"
date = 2026-08-21
+++

![un coucher de soleil](assets/pic.png)
EOF
cat > "$CONTENT/blog/bilingue/index.fr.md" <<'EOF'
+++
title = "Bilingue FR"
date = 2026-08-21
+++

![soleil](assets/pic.png)
EOF
cat > "$CONTENT/blog/bilingue/index.en.md" <<'EOF'
+++
title = "Bilingual EN"
lang = "en"
date = 2026-08-21
+++

![sun](assets/pic.png)
EOF

# The legacy slug must remain readable alongside the Atom feed.
cat > "$CONTENT/blog/feed.xml/index.fr.md" <<'EOF'
+++
title = "Billet du flux"
date = 2026-08-22
+++

Contenu français du billet.
EOF
cat > "$CONTENT/blog/feed.xml/index.en.md" <<'EOF'
+++
title = "Feed post"
date = 2026-08-22
+++

English post body.
EOF

# --- boot --------------------------------------------------------------------
# Pre-build so a cargo compile can't eat the boot-poll window, then run the
# binary directly; on boot failure show the server log tail for diagnosis.
cd "$ROOT"
cargo build --locked -q -p phos-web || fail "cargo build -p phos-web failed"
# Check the shutdown log even if the caller normally suppresses info messages.
DATABASE_URL="$DB_URL" CONTENT_DIR="$CONTENT" MEDIA_DIR="$MEDIA" \
PUBLIC_ORIGIN="$BASE" RUST_LOG=info \
KROKI_URL="http://127.0.0.1:1" PHOS_BIND="127.0.0.1:$PORT" PHOS_DEV=1 \
MEDIA_GEN_BUN="$BUN" MEDIA_GEN_TOOL="$ROOT/tools/media-gen.ts" \
  "$ROOT/target/debug/phos-web" > "$WORK/server.log" 2>&1 &
SERVER_PID=$!
poll_until 60 "server boot" curl -fsS "$BASE/healthz" || {
  echo "--- server.log tail ---" >&2
  tail -20 "$WORK/server.log" >&2
  fail "server did not come up"
}
ok "server up, healthz 200"

# --- pages & media -----------------------------------------------------------
[ "$(code "$BASE/")" = "302" ] || fail "root not 302"
curl -sI "$BASE/" | grep -i '^vary: accept-language' >/dev/null || fail "root missing Vary"
ok "root 302 + Vary"

"$BUN" "$ROOT/scripts/check-home.ts" "$BASE" || fail "home to article and translation"
ok "home links, article bodies, translations and Atom feed"

if [[ ${PHOS_E2E_CHECK_ASSETS:-0} == 1 ]]; then
  for lang in fr en; do
    curl -fsS "$BASE/$lang/" > "$WORK/home.html"
    "$BUN" "$ROOT/scripts/check-image-assets.ts" "$WORK/home.html" "$BASE/$lang/"
  done
fi

PAGE="$WORK/page.html"
curl -fsS "$BASE/fr/blog/post-fr" > "$PAGE" || fail "unit page"
grep -q '<picture>' "$PAGE" || fail "no <picture> in $(head -c 400 "$PAGE")"
VURL="$(grep -o '/m/blog/post-fr/[0-9a-f]*-480[.]webp' "$PAGE" | head -1)"
[ -n "$VURL" ] || fail "no /m variant URL in page"
curl -fsS "$BASE$VURL" > "$WORK/variant.webp" || fail "variant $VURL not served"
[ -s "$WORK/variant.webp" ] || fail "variant empty"
curl -sI "$BASE$VURL" | grep -i '^cache-control: public, max-age=31536000, immutable' >/dev/null || fail "variant not immutable"
curl -sI "$BASE$VURL" | grep -i '^x-content-type-options: nosniff' >/dev/null || fail "variant missing nosniff"
ok "picture + /m variant served immutable"

grep -q 'src="/c/blog/post-fr/assets/pic.png"' "$PAGE" || fail "no /c fallback img"
[ "$(curl -s -o /dev/null -w '%{http_code}' -H 'Range: bytes=0-1' "$BASE/c/blog/post-fr/assets/pic.png")" = "206" ] \
  || fail "/c range request"
curl -sI "$BASE/c/blog/post-fr/assets/pic.png" | grep -i '^cache-control: public, max-age=3600' >/dev/null || fail "/c cache-control"
ok "/c fallback + range + cache"

# bilingual cross-link (B3 final-review residual pin)
curl -fsS "$BASE/fr/blog/bilingue" > "$WORK/bi.html" || fail "bilingual fr page"
grep -q 'href="/en/blog/bilingue" rel="alternate" hreflang="en"' "$WORK/bi.html" \
  || fail "no translation link ($(grep -o 'hreflang="en"[^>]*' "$WORK/bi.html" | head -2))"
ok "bilingual translation link"

curl -fsS "$BASE/fr/search?q=image" | grep "Billet" >/dev/null || fail "search"
curl -fsS "$BASE/fr/blog/feed.xml" | grep "<?xml" >/dev/null || fail "feed"
ok "search + feed"

# --- watcher: live publish + delete sweep -------------------------------------
mkdir -p "$CONTENT/blog/live-unit"
cat > "$CONTENT/blog/live-unit/index.md" <<'EOF'
+++
title = "Live"
lang = "fr"
date = 2026-08-21
+++

En direct.
EOF
poll_until 20 "watcher did not ingest live unit" curl -fsS "$BASE/fr/blog/live-unit" \
  || fail "watcher did not ingest live unit"
ok "watcher live publish"

rm -rf "$CONTENT/blog/post-fr"
poll_until 20 "sweep did not 404 deleted unit" \
  gone "$BASE/fr/blog/post-fr" \
  || fail "sweep did not 404 deleted unit"
poll_until 20 "variant files removed by sweep GC" dirempty "$MEDIA/blog/post-fr" \
  || fail "variant files not removed by sweep GC"
ok "delete sweep + media file GC"

# --- SIGTERM graceful drain ----------------------------------------------------
kill -TERM "$SERVER_PID"
for _ in $(seq 1 20); do kill -0 "$SERVER_PID" 2>/dev/null || break; sleep 1; done
grep -q "shutdown signal received" "$WORK/server.log" || fail "no graceful-shutdown log"
SERVER_PID=""
ok "SIGTERM graceful shutdown"

echo "E2E PASS"
