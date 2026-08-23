//! DB store layer (spec §5.1–§5.2): upsert with per-language FTS, diagram
//! junction, sweep of dead units, garbage collection of diagrams.

use sqlx::PgPool;
use std::collections::{HashMap, HashSet};

/// Everything one reconcile pass writes for a unit.
pub struct UnitToStore<'a> {
    pub source_path: &'a str,
    pub kind: &'a str,
    pub slug: &'a str,
    pub lang: &'a str,
    pub title: &'a str,
    pub published_at: chrono::NaiveDate,
    pub tags: &'a [String],
    pub draft: bool,
    pub content_hash: &'a str,
    pub lang_hash: &'a str,
    pub rendered_html: &'a str,
    pub body_source: &'a str,
    pub diagram_hashes: &'a [String],
    pub images: &'a [ImageToStore],
}

/// One variant-processed image of a unit (decision 20). `relpath` is
/// relative to the unit dir; `source_hash` is the tool-computed SHA-256.
pub struct ImageToStore {
    pub relpath: String,
    pub source_hash: String,
    pub variants: Vec<VariantToStore>,
}

/// One generated variant file. `relpath` is relative to MEDIA_DIR:
/// `{kind}/{slug}/{hash}-{width}.{format}`.
pub struct VariantToStore {
    pub width: i32,
    pub format: String,
    pub relpath: String,
}

pub async fn load_unit_hashes(pool: &PgPool) -> Result<HashMap<String, String>, sqlx::Error> {
    let rows: Vec<(String, String)> = sqlx::query_as("SELECT source_path, content_hash FROM units")
        .fetch_all(pool)
        .await?;
    Ok(rows.into_iter().collect())
}

/// Every diagram hash already stored (spec §5.1: render only on hash miss).
pub async fn load_diagram_hashes(pool: &PgPool) -> Result<HashSet<String>, sqlx::Error> {
    let rows: Vec<(String,)> = sqlx::query_as("SELECT hash FROM diagrams")
        .fetch_all(pool)
        .await?;
    Ok(rows.into_iter().map(|(h,)| h).collect())
}

pub async fn units_with_missing_diagrams(pool: &PgPool) -> Result<HashSet<String>, sqlx::Error> {
    let rows: Vec<(String,)> = sqlx::query_as(
        "SELECT DISTINCT u.source_path \
         FROM units u \
         JOIN unit_diagrams ud ON ud.unit_id = u.id \
         LEFT JOIN diagrams d ON d.hash = ud.hash \
         WHERE d.hash IS NULL",
    )
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(|(p,)| p).collect())
}

/// One transaction: unit upsert (FTS computed in SQL, spec §5.2), junction
/// replace, diagram inserts. `updated_at` is set explicitly (no trigger).
/// Returns the replaced units' variant relpaths (media-root-relative) for
/// post-commit unlink.
pub async fn upsert_unit(
    pool: &PgPool,
    u: &UnitToStore<'_>,
    svgs: &[(String, String)],
) -> Result<Vec<String>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query(
        r#"INSERT INTO units (
               source_path, kind, slug, lang, title, published_at, tags, draft,
               content_hash, rendered_html, tsv, lang_hash, updated_at
           ) VALUES (
               $1, $2, $3, $4, $5, $6, $7, $8, $9, $10,
               to_tsvector(CASE $4::text WHEN 'fr' THEN 'french' ELSE 'english' END::regconfig, $5 || ' ' || $11),
               $12, now()
           )
           ON CONFLICT (source_path) DO UPDATE SET
               kind = EXCLUDED.kind, slug = EXCLUDED.slug, lang = EXCLUDED.lang,
               title = EXCLUDED.title, published_at = EXCLUDED.published_at,
               tags = EXCLUDED.tags, draft = EXCLUDED.draft,
               content_hash = EXCLUDED.content_hash, rendered_html = EXCLUDED.rendered_html,
               tsv = EXCLUDED.tsv,
               lang_hash = EXCLUDED.lang_hash,
               updated_at = CASE WHEN units.lang_hash IS DISTINCT FROM EXCLUDED.lang_hash
                                 THEN now() ELSE units.updated_at END"#,
    )
    .bind(u.source_path)
    .bind(u.kind)
    .bind(u.slug)
    .bind(u.lang)
    .bind(u.title)
    .bind(u.published_at)
    .bind(u.tags)
    .bind(u.draft)
    .bind(u.content_hash)
    .bind(u.rendered_html)
    .bind(u.body_source)
    .bind(u.lang_hash)
    .execute(&mut *tx)
    .await?;

    sqlx::query(
        "DELETE FROM unit_diagrams WHERE unit_id = (SELECT id FROM units WHERE source_path = $1)",
    )
    .bind(u.source_path)
    .execute(&mut *tx)
    .await?;
    if !u.diagram_hashes.is_empty() {
        sqlx::query(
            "INSERT INTO unit_diagrams (unit_id, hash) \
             SELECT id, h FROM units, unnest($2::text[]) AS h WHERE source_path = $1 \
             ON CONFLICT DO NOTHING",
        )
        .bind(u.source_path)
        .bind(u.diagram_hashes)
        .execute(&mut *tx)
        .await?;
    }
    // Collect + delete variant rows BEFORE the media_images delete: the
    // cascade would otherwise kill them first and return an empty set.
    let orphan_files: Vec<String> = sqlx::query_as(
        "DELETE FROM media_variants v USING media_images i \
         WHERE v.image_id = i.id \
           AND i.unit_id = (SELECT id FROM units WHERE source_path = $1) \
         RETURNING v.relpath",
    )
    .bind(u.source_path)
    .fetch_all(&mut *tx)
    .await?
    .into_iter()
    .map(|(r,)| r)
    .collect();
    sqlx::query(
        "DELETE FROM media_images WHERE unit_id = (SELECT id FROM units WHERE source_path = $1)",
    )
    .bind(u.source_path)
    .execute(&mut *tx)
    .await?;
    for image in u.images {
        let image_id: (i64,) = sqlx::query_as(
            "INSERT INTO media_images (unit_id, source_relpath, source_hash) \
             SELECT id, $2, $3 FROM units WHERE source_path = $1 RETURNING id",
        )
        .bind(u.source_path)
        .bind(&image.relpath)
        .bind(&image.source_hash)
        .fetch_one(&mut *tx)
        .await?;
        for v in &image.variants {
            sqlx::query(
                "INSERT INTO media_variants (image_id, width, format, relpath) VALUES ($1, $2, $3, $4)",
            )
            .bind(image_id.0)
            .bind(v.width)
            .bind(&v.format)
            .bind(&v.relpath)
            .execute(&mut *tx)
            .await?;
        }
    }
    for (hash, svg) in svgs {
        sqlx::query(
            "INSERT INTO diagrams (hash, svg) VALUES ($1, $2) ON CONFLICT (hash) DO NOTHING",
        )
        .bind(hash)
        .bind(svg)
        .execute(&mut *tx)
        .await?;
    }
    // Decision 20: only *replaced* files die. A re-upsert whose incoming
    // set re-references a relpath (text-only reprocess — unchanged image
    // bytes, same content hash, same relpaths) must not orphan that file:
    // the fresh rows (and a bilingual sibling's) still point at it.
    let new_paths: HashSet<&str> = u
        .images
        .iter()
        .flat_map(|i| i.variants.iter().map(|v| v.relpath.as_str()))
        .collect();
    let orphan_files: Vec<String> = orphan_files
        .into_iter()
        .filter(|r| !new_paths.contains(r.as_str()))
        .collect();
    tx.commit().await?;
    Ok(orphan_files)
}

/// Result of the sweep: dead unit count plus the media-root-relative paths
/// of variant files whose rows died (caller unlinks the files).
pub struct SweepOutcome {
    pub units: u64,
    pub media_files: Vec<String>,
}

/// Remove units whose source_path is not in the live set (spec §5.1 sweep).
/// Cascades media rows; their variant file paths are returned for deletion.
pub async fn sweep(pool: &PgPool, live: &[String]) -> Result<SweepOutcome, sqlx::Error> {
    let mut tx = pool.begin().await?;
    // Collect + delete variant rows BEFORE the units delete: the cascade
    // would otherwise kill them first and return an empty set.
    let media_files: Vec<String> = sqlx::query_as(
        "WITH dead AS (SELECT id FROM units WHERE NOT (source_path = ANY($1))), \
         gone AS (DELETE FROM media_images WHERE unit_id IN (SELECT id FROM dead) RETURNING id) \
         DELETE FROM media_variants WHERE image_id IN (SELECT id FROM gone) RETURNING relpath",
    )
    .bind(live)
    .fetch_all(&mut *tx)
    .await?
    .into_iter()
    .map(|(r,)| r)
    .collect();
    let units = sqlx::query("DELETE FROM units WHERE NOT (source_path = ANY($1))")
        .bind(live)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    tx.commit().await?;
    Ok(SweepOutcome { units, media_files })
}

/// Stored image relpaths per unit source_path (degraded-media retry set).
pub async fn load_media_relpaths(
    pool: &PgPool,
) -> Result<HashMap<String, HashSet<String>>, sqlx::Error> {
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT u.source_path, mi.source_relpath \
         FROM units u JOIN media_images mi ON mi.unit_id = u.id",
    )
    .fetch_all(pool)
    .await?;
    let mut map: HashMap<String, HashSet<String>> = HashMap::new();
    for (path, rel) in rows {
        map.entry(path).or_default().insert(rel);
    }
    Ok(map)
}

/// Drop diagrams no live unit references (spec §5.1 GC).
pub async fn gc_diagrams(pool: &PgPool) -> Result<u64, sqlx::Error> {
    let res =
        sqlx::query("DELETE FROM diagrams WHERE hash NOT IN (SELECT hash FROM unit_diagrams)")
            .execute(pool)
            .await?;
    Ok(res.rows_affected())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    async fn pool() -> PgPool {
        let url = std::env::var("DATABASE_URL").expect("run via `just test-integration`");
        let pool = PgPool::connect(&url).await.unwrap();
        sqlx::query("DELETE FROM unit_diagrams")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM media_variants")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM media_images")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM units")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM diagrams")
            .execute(&pool)
            .await
            .unwrap();
        pool
    }

    fn rec<'a>(source_path: &'a str, lang: &'a str, hash: &'a str) -> UnitToStore<'a> {
        UnitToStore {
            source_path,
            kind: "blog",
            slug: "hello",
            lang,
            title: "Hello",
            published_at: NaiveDate::from_ymd_opt(2026, 8, 17).unwrap(),
            tags: &[],
            draft: false,
            content_hash: hash,
            lang_hash: "lh",
            rendered_html: "<p>running cows</p>",
            body_source: "running cows",
            diagram_hashes: &[],
            images: &[],
        }
    }

    fn img(relpath: &str, hash: &str, widths: &[i32]) -> ImageToStore {
        ImageToStore {
            relpath: relpath.to_string(),
            source_hash: hash.to_string(),
            variants: widths
                .iter()
                .flat_map(|w| {
                    ["webp", "avif"].iter().map(move |f| VariantToStore {
                        width: *w,
                        format: f.to_string(),
                        relpath: format!("blog/hello/{hash}-{w}.{f}"),
                    })
                })
                .collect(),
        }
    }

    #[tokio::test]
    #[ignore = "requires `just dev-infra && just db-reset`"]
    async fn upsert_writes_row_with_lang_specific_fts() {
        use sqlx::Row;
        let pool = pool().await;
        upsert_unit(&pool, &rec("blog/hello/index.md", "fr", "h1"), &[])
            .await
            .unwrap();
        upsert_unit(&pool, &rec("blog/en/index.md", "en", "h2"), &[])
            .await
            .unwrap();
        // corpus must stem differently per config (en: 'run'; fr: 'running'),
        // else a wrong-config bug would go unnoticed.
        let (discriminates,): (bool,) = sqlx::query_as(
            "SELECT to_tsvector('french'::regconfig, 'Hello' || ' ' || 'running cows') \
             <> to_tsvector('english'::regconfig, 'Hello' || ' ' || 'running cows')",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(
            discriminates,
            "fixture corpus must distinguish french/english"
        );
        // expected vectors computed by Postgres itself — deterministic
        let fr: (bool,) = sqlx::query_as(
            "SELECT tsv = to_tsvector('french'::regconfig, 'Hello' || ' ' || 'running cows') \
             FROM units WHERE source_path = 'blog/hello/index.md'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let en: (bool,) = sqlx::query_as(
            "SELECT tsv = to_tsvector('english'::regconfig, 'Hello' || ' ' || 'running cows') \
             FROM units WHERE source_path = 'blog/en/index.md'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(fr.0, "french config applied");
        assert!(en.0, "english config applied");
        let title: String =
            sqlx::query("SELECT title FROM units WHERE source_path = 'blog/hello/index.md'")
                .fetch_one(&pool)
                .await
                .unwrap()
                .get("title");
        assert_eq!(title, "Hello");
    }

    #[tokio::test]
    #[ignore = "requires `just dev-infra && just db-reset`"]
    async fn upsert_twice_updates_not_duplicates() {
        let pool = pool().await;
        upsert_unit(&pool, &rec("blog/hello/index.md", "fr", "h1"), &[])
            .await
            .unwrap();
        let mut second = rec("blog/hello/index.md", "fr", "h2");
        second.title = "Hello v2";
        upsert_unit(&pool, &second, &[]).await.unwrap();
        let n: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM units")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(n.0, 1);
        let t: (String,) = sqlx::query_as("SELECT title FROM units")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(t.0, "Hello v2");
    }

    #[tokio::test]
    #[ignore = "requires `just dev-infra && just db-reset`"]
    async fn lang_hash_gates_updated_at_bumps() {
        let pool = pool().await;
        upsert_unit(&pool, &rec("blog/hello/index.md", "fr", "h1"), &[])
            .await
            .unwrap();
        let (u1,): (String,) = sqlx::query_as(
            "SELECT updated_at::text FROM units WHERE source_path = 'blog/hello/index.md'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        // reprocess with a DIFFERENT unit hash but the SAME lang text
        // (asset-only change / degraded retry): updated_at preserved bit-for-bit
        let mut same_lang = rec("blog/hello/index.md", "fr", "h2");
        same_lang.title = "Hello v2";
        upsert_unit(&pool, &same_lang, &[]).await.unwrap();
        let (u2,): (String,) = sqlx::query_as(
            "SELECT updated_at::text FROM units WHERE source_path = 'blog/hello/index.md'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(u1, u2, "lang text unchanged -> timestamp preserved exactly");
        // lang text edit: bump
        let mut edited = rec("blog/hello/index.md", "fr", "h3");
        edited.lang_hash = "lh-edited";
        upsert_unit(&pool, &edited, &[]).await.unwrap();
        let (u3,): (String,) = sqlx::query_as(
            "SELECT updated_at::text FROM units WHERE source_path = 'blog/hello/index.md'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_ne!(u2, u3, "lang hash changed -> timestamp bumped");
    }

    #[tokio::test]
    #[ignore = "requires `just dev-infra && just db-reset`"]
    async fn duplicate_kind_slug_lang_is_an_error() {
        let pool = pool().await;
        upsert_unit(&pool, &rec("blog/hello/index.md", "fr", "h1"), &[])
            .await
            .unwrap();
        let mut dup = rec("blog/hello2/index.md", "fr", "h9");
        dup.slug = "hello";
        assert!(upsert_unit(&pool, &dup, &[]).await.is_err());
    }

    #[tokio::test]
    #[ignore = "requires `just dev-infra && just db-reset`"]
    async fn junction_and_missing_diagram_detection() {
        let pool = pool().await;
        let hashes = vec!["d1".to_string(), "d2".to_string()];
        let mut r = rec("blog/hello/index.md", "fr", "h1");
        r.diagram_hashes = &hashes;
        upsert_unit(&pool, &r, &[("d1".into(), "<svg/>".into())])
            .await
            .unwrap();
        let missing = units_with_missing_diagrams(&pool).await.unwrap();
        assert_eq!(missing, ["blog/hello/index.md".to_string()].into());
        upsert_unit(&pool, &r, &[("d2".into(), "<svg2/>".into())])
            .await
            .unwrap();
        assert!(units_with_missing_diagrams(&pool).await.unwrap().is_empty());
        let hashes = load_unit_hashes(&pool).await.unwrap();
        assert_eq!(hashes["blog/hello/index.md"], "h1");
        let diagrams = load_diagram_hashes(&pool).await.unwrap();
        assert_eq!(diagrams.len(), 2);
    }

    #[tokio::test]
    #[ignore = "requires `just dev-infra && just db-reset`"]
    async fn sweep_deletes_dead_units_and_cascades() {
        let pool = pool().await;
        upsert_unit(&pool, &rec("blog/a/index.md", "fr", "h1"), &[])
            .await
            .unwrap();
        // distinct slug: (kind, slug, lang) is UNIQUE (Task 1 schema)
        let mut b = rec("blog/b/index.md", "fr", "h2");
        b.slug = "bravo";
        upsert_unit(&pool, &b, &[]).await.unwrap();
        let n = sweep(&pool, &["blog/a/index.md".to_string()])
            .await
            .unwrap()
            .units;
        assert_eq!(n, 1);
        let left: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM units")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(left.0, 1);
    }

    #[tokio::test]
    #[ignore = "requires `just dev-infra && just db-reset`"]
    async fn upsert_stores_and_replaces_media_rows() {
        let pool = pool().await;
        let images = vec![img("assets/pic.jpg", "h1", &[480, 960])];
        let mut r = rec("blog/hello/index.md", "fr", "h1");
        r.images = &images;
        upsert_unit(&pool, &r, &[]).await.unwrap();
        let relpaths = load_media_relpaths(&pool).await.unwrap();
        assert_eq!(
            relpaths["blog/hello/index.md"],
            ["assets/pic.jpg".to_string()].into()
        );
        let (variants,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM media_variants")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(variants, 4, "2 widths × 2 formats");
        // re-upsert with a different image set replaces rows atomically
        let images2 = vec![img("assets/other.png", "h2", &[480])];
        let mut r2 = rec("blog/hello/index.md", "fr", "h2");
        r2.images = &images2;
        upsert_unit(&pool, &r2, &[]).await.unwrap();
        let (variants,): (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM media_variants mv \
             JOIN media_images mi ON mi.id = mv.image_id \
             JOIN units u ON u.id = mi.unit_id WHERE u.source_path = 'blog/hello/index.md'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(variants, 2, "old rows replaced, not merged");
        assert_eq!(
            load_media_relpaths(&pool).await.unwrap()["blog/hello/index.md"],
            ["assets/other.png".to_string()].into()
        );
    }

    #[tokio::test]
    #[ignore = "requires `just dev-infra && just db-reset`"]
    async fn sweep_cascades_and_returns_media_files() {
        let pool = pool().await;
        let images = vec![img("assets/pic.jpg", "h1", &[480])];
        let mut r = rec("blog/a/index.md", "fr", "h1");
        r.images = &images;
        upsert_unit(&pool, &r, &[]).await.unwrap();
        let mut b = rec("blog/b/index.md", "fr", "h2");
        b.slug = "bravo";
        upsert_unit(&pool, &b, &[]).await.unwrap();
        let out = sweep(&pool, &["blog/b/index.md".to_string()])
            .await
            .unwrap();
        assert_eq!(out.units, 1);
        assert_eq!(
            out.media_files.len(),
            2,
            "both format files of the dying unit are reported"
        );
        assert!(out.media_files.iter().all(|f| f.starts_with("blog/hello/")));
        let (left,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM media_images")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(left, 0, "media rows die with their unit");
    }

    #[tokio::test]
    #[ignore = "requires `just dev-infra && just db-reset`"]
    async fn gc_removes_unreferenced_diagrams() {
        let pool = pool().await;
        let hashes = vec!["d1".to_string()];
        let mut r = rec("blog/a/index.md", "fr", "h1");
        r.diagram_hashes = &hashes;
        upsert_unit(&pool, &r, &[("d1".into(), "<svg/>".into())])
            .await
            .unwrap();
        sqlx::query("INSERT INTO diagrams (hash, svg) VALUES ('orphan', '<svg/>')")
            .execute(&pool)
            .await
            .unwrap();
        let n = gc_diagrams(&pool).await.unwrap();
        assert_eq!(n, 1);
        let kept: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM diagrams WHERE hash = 'd1'")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(kept.0, 1);
    }

    #[tokio::test]
    #[ignore = "requires `just dev-infra && just db-reset`"]
    async fn sweep_then_gc_cleans_unit_diagrams() {
        let pool = pool().await;
        let hashes = vec!["d1".to_string()];
        let mut r = rec("blog/a/index.md", "fr", "h1");
        r.diagram_hashes = &hashes;
        upsert_unit(&pool, &r, &[("d1".into(), "<svg/>".into())])
            .await
            .unwrap();
        sweep(&pool, &[]).await.unwrap();
        assert_eq!(
            gc_diagrams(&pool).await.unwrap(),
            1,
            "diagram row dies with its last reference"
        );
    }
}
