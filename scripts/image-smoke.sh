#!/usr/bin/env bash
# Container smoke test: proves the image boots, migrates, serves, and that
# media-gen (bun + sharp) works inside the container (decision 20).
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BUN="/home/michel/.bun/bin/bun"
NET="phos-smoke-$$"; PG="phos-pg-$$"; APP="phos-app-$$"
PORT=3998
WORK="$(mktemp -d /tmp/phos-smoke.XXXXXX)"
cleanup() {
  docker rm -f "$APP" "$PG" >/dev/null 2>&1 || true
  docker network rm "$NET" >/dev/null 2>&1 || true
  rm -rf "$WORK"
}
trap cleanup EXIT

fail() { echo "SMOKE FAIL: $*" >&2; exit 1; }
ok()   { echo "ok: $*" ; }

docker network create "$NET" >/dev/null
docker run -d --name "$PG" --network "$NET" -e POSTGRES_USER=phos \
  -e POSTGRES_PASSWORD=password -e POSTGRES_DB=phosmachina postgres:16-alpine >/dev/null
for _ in $(seq 1 30); do
  docker exec "$PG" pg_isready -U phos -d phosmachina >/dev/null 2>&1 && break; sleep 1
done
docker exec "$PG" pg_isready -U phos -d phosmachina >/dev/null || fail "postgres did not start"

"$BUN" "$ROOT/tools/fixture.ts" "$WORK/pic.png" 2000 1000
# Pre-create the media mount: dockerd would create a missing bind source as
# root:root, and the container's non-root phos user could not write variants.
mkdir -p "$WORK/content/blog/picpost/assets" "$WORK/media"
cp "$WORK/pic.png" "$WORK/content/blog/picpost/assets/pic.png"
cat > "$WORK/content/blog/picpost/index.md" <<'EOF'
+++
title = "Pics"
lang = "fr"
date = 2026-08-21
+++

![soleil](assets/pic.png)
EOF

docker run -d --name "$APP" --network "$NET" -p "127.0.0.1:$PORT:3000" \
  -e DATABASE_URL=postgres://phos:password@$PG:5432/phosmachina \
  -e KROKI_URL=http://127.0.0.1:1 \
  -v "$WORK/content:/app/content" -v "$WORK/media:/app/media" \
  phosmachina:dev >/dev/null

for _ in $(seq 1 45); do curl -fsS "http://127.0.0.1:$PORT/healthz" >/dev/null 2>&1 && break; sleep 1
done
curl -fsS "http://127.0.0.1:$PORT/healthz" >/dev/null || fail "app unhealthy: $(docker logs "$APP" 2>&1 | tail -10)"
ok "container healthy (DB-aware healthz)"

curl -fsS "http://127.0.0.1:$PORT/fr/blog/picpost" > "$WORK/page.html" || fail "unit page: $(docker logs "$APP" 2>&1 | tail -10)"
grep -q '<picture>' "$WORK/page.html" || fail "no <picture> — media-gen broken in image? $(docker logs "$APP" 2>&1 | grep -i media | tail -3)"
VURL="$(grep -o '/m/blog/picpost/[0-9a-f]*-480[.]webp' "$WORK/page.html" | head -1)"
[ -n "$VURL" ] && curl -fsS "http://127.0.0.1:$PORT$VURL" >/dev/null || fail "variant not served in image"
ok "media-gen works inside the image (picture + variant)"

# bun's --entry-naming hash is base36 (e.g. main-04weq6mg.js), while the
# fingerprinted CSS uses sha-256 hex — [0-9a-z] covers both.
grep -q 'main-[0-9a-z]*\.\(js\|css\)' "$WORK/page.html" || fail "hashed entries not referenced"
curl -fsS "http://127.0.0.1:$PORT/static/$(grep -o 'main-[0-9a-z]*\.js' "$WORK/page.html" | head -1)" >/dev/null || fail "hashed JS not embedded"
ok "hashed assets embedded"

echo "SMOKE PASS"
