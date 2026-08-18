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
    pub rendered_html: &'a str,
    pub body_source: &'a str,
    pub diagram_hashes: &'a [String],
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
pub async fn upsert_unit(
    pool: &PgPool,
    u: &UnitToStore<'_>,
    svgs: &[(String, String)],
) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query(
        r#"INSERT INTO units (
               source_path, kind, slug, lang, title, published_at, tags, draft,
               content_hash, rendered_html, tsv, updated_at
           ) VALUES (
               $1, $2, $3, $4, $5, $6, $7, $8, $9, $10,
               to_tsvector(CASE $4::text WHEN 'fr' THEN 'french' ELSE 'english' END::regconfig, $5 || ' ' || $11),
               now()
           )
           ON CONFLICT (source_path) DO UPDATE SET
               kind = EXCLUDED.kind, slug = EXCLUDED.slug, lang = EXCLUDED.lang,
               title = EXCLUDED.title, published_at = EXCLUDED.published_at,
               tags = EXCLUDED.tags, draft = EXCLUDED.draft,
               content_hash = EXCLUDED.content_hash, rendered_html = EXCLUDED.rendered_html,
               tsv = EXCLUDED.tsv, updated_at = now()"#,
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
    for (hash, svg) in svgs {
        sqlx::query(
            "INSERT INTO diagrams (hash, svg) VALUES ($1, $2) ON CONFLICT (hash) DO NOTHING",
        )
        .bind(hash)
        .bind(svg)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await
}

/// Remove units whose source_path is not in the live set (spec §5.1 sweep).
pub async fn sweep(pool: &PgPool, live: &[String]) -> Result<u64, sqlx::Error> {
    let res = sqlx::query("DELETE FROM units WHERE NOT (source_path = ANY($1))")
        .bind(live)
        .execute(pool)
        .await?;
    Ok(res.rows_affected())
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
            rendered_html: "<p>running cows</p>",
            body_source: "running cows",
            diagram_hashes: &[],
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
            .unwrap();
        assert_eq!(n, 1);
        let left: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM units")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(left.0, 1);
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
