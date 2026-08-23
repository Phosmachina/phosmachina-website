-- Decision 19 amended (2026-08-23): per-language updated_at. Each unit's own
-- index-file hash gates the bump; the dir-wide content_hash still gates
-- reprocessing. DEFAULT '' only smooths pre-existing rows (fixtures).
ALTER TABLE units ADD COLUMN lang_hash TEXT NOT NULL DEFAULT '';
