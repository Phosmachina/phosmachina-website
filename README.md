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
webp+avif variants under `MEDIA_DIR` (default `media/`, disposable — delete
it and reingest to rebuild). Pages render `<picture>` with the original
`/c/` URL as fallback; gif/svg stay plain images. The pipeline is one
`bun tools/media-gen.ts` spawn per reconcile pass; if it fails, images
degrade to `/c/` and retry on the next pass. `just media-build` regenerates
the whole tree in bulk.
