-- Spec §5.1–§5.2: units hold metadata + rendered HTML + content hash;
-- tsv is computed by the app at ingest (per-language FTS config).
CREATE TABLE units (
    id           BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    source_path  TEXT NOT NULL UNIQUE,
    kind         TEXT NOT NULL CHECK (kind IN ('blog', 'docs', 'art')),
    slug         TEXT NOT NULL,
    lang         TEXT NOT NULL CHECK (lang IN ('fr', 'en')),
    title        TEXT NOT NULL,
    published_at DATE NOT NULL,
    tags         TEXT[] NOT NULL DEFAULT '{}',
    draft        BOOLEAN NOT NULL DEFAULT FALSE,
    content_hash TEXT NOT NULL,
    rendered_html TEXT NOT NULL,
    tsv          tsvector,
    created_at   TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at   TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (kind, slug, lang)
);

CREATE INDEX units_tsv_idx ON units USING GIN (tsv);
CREATE INDEX units_kind_published_idx ON units (kind, published_at DESC);

-- Spec §5.3: rendered mermaid SVGs keyed by content hash.
CREATE TABLE diagrams (
    hash       TEXT PRIMARY KEY,
    svg        TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- Spec §5.1: which diagrams a unit references (rendered HTML embeds their
-- hash URLs). Drives retry-on-degraded and diagram garbage collection.
CREATE TABLE unit_diagrams (
    unit_id BIGINT NOT NULL REFERENCES units(id) ON DELETE CASCADE,
    hash    TEXT NOT NULL,
    PRIMARY KEY (unit_id, hash)
);
