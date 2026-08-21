-- Spec §6 / decision 20: variant rows for content images. media_images is
-- per-unit (unit-relative source path + source hash); media_variants is per
-- (image, width, format) with the media-root-relative file path. Both die
-- with their unit (ON DELETE CASCADE); the sweep collects variant relpaths
-- before deleting so reconcile can unlink the files.
CREATE TABLE media_images (
    id             BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    unit_id        BIGINT NOT NULL REFERENCES units(id) ON DELETE CASCADE,
    source_relpath TEXT NOT NULL,
    source_hash    TEXT NOT NULL,
    UNIQUE (unit_id, source_relpath)
);

CREATE TABLE media_variants (
    image_id BIGINT NOT NULL REFERENCES media_images(id) ON DELETE CASCADE,
    width    INT NOT NULL,
    format   TEXT NOT NULL CHECK (format IN ('webp', 'avif')),
    relpath  TEXT NOT NULL,
    PRIMARY KEY (image_id, width, format)
);
