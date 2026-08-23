# Phosmachina — website

The real site: 3-crate Rust workspace (phos-core, phos-content, phos-web).
Spec: `../docs/superpowers/specs/2026-08-16-phosmachina-redesign.md`

## Dev loop (host)

```bash
cp .env.example .env            # first clone only — then uncomment DATABASE_URL
just dev-infra --profile diagrams  # postgres + kroki (diagram rendering; skip the profile for postgres only)
just db-reset                   # drop/recreate both DBs, apply migrations; ingest step is guarded (see below)

# two terminals for live work:
just dev-assets                 # bun + sass watch -> frontend/dist/static (livereload wired when PHOS_DEV=1)
just dev-rust-watch             # bacon run -p phos-web  (cargo install bacon --locked)

just build-assets               # one-off bundle into frontend/dist/static (served at /static via rust-embed)

just check && just test         # Docker-free suites (frontend fragments: bun test in frontend/)
just test-integration           # DB-backed, serialized — requires dev-infra + db-reset first
```

## Configuration

Every variable with its default is listed in `.env.example`. Three have
behaviour worth spelling out:

- `CONTENT_DIR` (default `content`) — scanned once at boot, then watched
  (notify, 500 ms debounce; `SIGHUP` forces an immediate pass). A missing
  directory is a hard error for ingestion — the boot pass bails and logs
  loudly — but the server still comes up and serves, with the watcher
  disabled. `just db-reset` guards its ingest step on the directory's
  presence, so a fresh clone (no `content/` yet) resets cleanly.
- `PUBLIC_ORIGIN` (default `http://localhost:3000`) — absolute origin of the
  public site, used for Atom feed self-links and entry IDs. No trailing slash.
- `STATIC_ORIGIN` (default: unset) — when set, requests whose `Host` matches
  this origin are dispatched to a static-only router (`/c/*` content assets,
  `/assets/diagrams/*`, `/static/*` bundles), and asset URLs in rendered HTML
  are emitted with this prefix. Unset, everything is served same-origin from
  one router.

## Content layout

`CONTENT_DIR` holds one directory per slug under a kind dir (`blog`, `docs`,
`art`). A slug dir is either monolingual — `index.md`, one unit, `lang` from
its front-matter — or bilingual, with one file per language (`index.fr.md`,
`index.en.md`): each file is its own unit, the `lang` comes from the
filename, and a front-matter `lang` may repeat it but must not contradict it
(a contradiction or mixing the two layouts in one dir is a scan error).
Shared assets live beside the index files and belong to every language of
the slug.

```text
content/
  blog/
    mon-billet/          # bilingual: two units, same slug
      index.fr.md
      index.en.md
      assets/cover.png   # shared by both languages
    old-post/            # monolingual: one unit, lang from front-matter
      index.md
```

## Media variants (decision 20)

Every raster image inside a content unit (`jpeg/png/webp/avif`, including
blog/docs `assets/`) is processed at ingestion into 480/960/1600/2400
webp+avif variants under `MEDIA_DIR` (default `media/`). Pages render
`<picture>` with the original `/c/` URL as fallback; gif/svg stay plain
images. The pipeline is one `bun tools/media-gen.ts` spawn per reconcile
pass; if it fails, images degrade to `/c/` and retry on the next pass.
`just media-build` regenerates the whole tree in bulk. For a large first
ingest, raise `MEDIA_GEN_TIMEOUT_SECS` or pre-warm the media tree (see
deployment below). A pass whose media generation fails re-arms itself
after 60 seconds — degraded `/c/` images self-heal without a content
change or restart.

`MEDIA_DIR` is regenerable from `CONTENT_DIR` — but **not** by deleting it
and reingesting: the degraded-retry check tests DB rows, not files, so a
reingest of unchanged sources sees nothing missing and rebuilds nothing
(pages keep emitting `/m` URLs that 404 — `<picture>` does not fall back on
a fetch failure). Recovery is re-running media-gen: the same source bytes
produce the same hashes and variant names, so the existing DB URLs resolve
again. Dev: `just media-build`. Server:

```bash
docker compose exec app /usr/local/bin/bun /app/tools/media-gen.ts \
  --content /app/content --media-root /app/media
```

## Deployment (decision 20: build on the server)

On the server (docker + a git checkout of this repo):

1. `cd deploy && cp .env.example .env` — set `POSTGRES_PASSWORD` (twice:
   once for the container, once inside `DATABASE_URL`), and the
   `PUBLIC_ORIGIN`/`STATIC_ORIGIN` pair.
2. Prepare the content/media bind mounts and hand them to the container's
   uid: `mkdir -p ../content ../media && sudo chown -R 1000:1000 ../content ../media`
   (the image runs as non-root uid 1000).
3. `docker compose up -d --build` — first build takes minutes (cargo-chef
   caches dependency layers; later builds are warm), then the app migrates,
   scans, and serves. With a large content tree, the first bulk media-gen
   pass can exceed its timeout and leave images on `/c/` until the next
   pass — raise `MEDIA_GEN_TIMEOUT_SECS`, or pre-warm the media tree with
   the app container up, then reingest without a restart
   (`docker compose kill -s HUP app`):

   ```bash
   docker compose exec app /usr/local/bin/bun /app/tools/media-gen.ts \
     --content /app/content --media-root /app/media
   ```

4. Point the external reverse proxy at `127.0.0.1:3000` for **both**
   `phosmachina.com` and `static.phosmachina.com` (Host-based dispatch,
   decision 17).

Updates: `git pull && docker compose build && docker compose up -d` —
unchanged content hash-matches and redeploys warm. Reingest without a
restart: `docker compose kill -s HUP app`. A self-hosted Forgejo (git +
container registry) replaces the manual flow later.

Logs: `docker compose logs -f app`.
