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

just check && just test         # Docker-free suites (frontend: bun run test in frontend/)
just test-integration           # DB-backed, serialized — requires dev-infra + db-reset first
```

`just e2e` exercises the HTTP journey from both home pages through the linked
posts and translations. It reconciles temporary fixtures against the test
database. For an isolated PostgreSQL instance, set `PHOS_E2E_DB_PORT` to its
local port. The script always uses the `phosmachina_test` database. It accepts
`BUN` for the executable path and `PHOS_E2E_DB_HOST` for the disposable service
host (default `localhost`). Set `PHOS_E2E_CHECK_ASSETS=1` after building the
frontend to verify the two entry URLs served on each homepage.

## Forgejo Actions

The [build gate](.forgejo/workflows/build-gate.yaml) runs on pull requests and
pushes to `master`. The `phos-site` runner uses the [toolchain image](ci/Dockerfile.runner)
with Rust, rustfmt, Clippy, Bun, Git and curl. Build it outside the job with
`docker build -f ci/Dockerfile.runner -t phos-site-runner .`. To reproduce a
specific toolchain, pass digest references as the `RUST_IMAGE` and `BUN_IMAGE`
build arguments. The default tags are `rust:1-bookworm` and `oven/bun:1`.

The checkout fetches the PR head or push SHA with the automatic Forgejo job
token, without storing credentials in Git. The job needs access to the
repository, Cargo and Bun dependency registries and an isolated PostgreSQL
service named `postgres`. Forgejo provisions `postgres:16-alpine` for the job,
with fresh test data and no published port. No repository secrets or Docker
socket are needed.

- `bash ci/check.sh` builds the frontend first with both Bun lockfiles enforced,
  requires a non-empty fingerprinted CSS and JS entry, then checks, builds and
  tests the locked Rust workspace. It checks formatting, reports Clippy warnings
  and runs the frontend, media and review-script tests.
- `bash ci/check.sh --integration` migrates the disposable database, runs
  the PostgreSQL tests serially and exercises the bilingual HTTP journey,
  translations, Atom, generated media, both homepage assets and shutdown.
  Run this step only in an isolated job with the service above. The fixtures
  replace the contents of its test database.

The live Kroki test, production image smoke test and browser checks with
a separate static origin remain separate qualifications. The gate runs the
review script tests without dispatching an agent review or publishing a report.

## Asynchronous review checks

`just test-frontend` runs the frontend fragments and CSS fingerprint tests.
`just test-smoke-assets` exercises the image asset checker without Docker or
network access. `just test-review-checks` checks selection validation and the
producer’s behaviour when no Docker job is enabled. The smoke test uses that same checker on the HTML served by
the container. The stylesheet `href` and module script `src` must each resolve
to a same-origin fingerprinted entry and return a non-empty HTTP 200 response
with the expected content type.

From a clean checkout, with Git and Bun on `PATH`, produce a version 1 review
report for the checked-out revision. Keep the report and its evidence logs in
a directory outside the checkout (or ignored by Git).

```bash
artifacts=$(mktemp -d)
bun scripts/review-checks.ts --subject local-landing --base master \
  --output "$artifacts/report.json"
```

In CI, pass the review subject (e.g. `pr-123`) and the corresponding base Git
SHA. The script resolves the base and records the full SHA of `HEAD`, runs both
Docker-free checks, and writes one JSON report for project `phosmachina`. The
`evidence` paths are relative to the report directory. Preserve that directory
with the JSON and its `review-evidence-*` logs as job artifacts, including when
the command exits nonzero. A failed or unavailable required check makes the
command exit nonzero. The producer requires a clean checkout. The separate
`image-smoke` check has status `unverified` unless explicitly enabled.

When the review queue provides a v1 selection, pass its file with
`--selection "$artifacts/selection.json"`. The selection uses the same report
identity (`version`, `project`, `subject`, `base`, `head`) and a subset of the
known checks containing only `id`, `profile`, `question` and `context`. The
producer validates every field and rejects duplicates before running any test.
Only the selected checks run and appear in the report. An image-only selection
without `--image-smoke` yields only an `unverified` image check and starts no
Docker job. A selection must contain 1 to 128 checks under the shared contract.
The producer rejects an empty selection. The queue skips the producer when
there is no remaining work.

For a future isolated CI job with Docker, install the host-side fixture tool's
dependencies (`cd tools && bun install --frozen-lockfile`), then run the same
command from the repository root with `--image-smoke`. This builds a fresh image
under a unique tag and starts its own temporary Postgres and app containers on
an isolated network (requires loopback port 3998 to be free). It includes the
build and smoke logs in the report evidence and removes the temporary image tag.
A build or smoke failure results in a nonzero exit. The resulting local files
are ready for ingestion by the review queue.

For future landing-page reviews, run this producer on each landing PR's exact
head and pass its report to the shared asynchronous review process. It covers
frontend tests and the common page shell's fingerprinted entries. Visual,
interaction and landing-specific behavior will need their own checks as the
landing evolves.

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

The Atom feed lives at `/{lang}/blog/feed.xml`. For a post stored under
`blog/feed.xml/`, the site emits `/{lang}/blog/entry/feed.xml` as its public
URL and Atom entry ID. Existing posts keep their source paths, database
identifiers and media paths. No migration or reingestion is required.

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
