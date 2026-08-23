//! Read-side queries (spec §4–§5): lists, detail, existence, search, feed,
//! diagram fetch. All public queries exclude drafts.

use sqlx::PgPool;

/// Card summary for lists (spec §4: blog/docs lists, home, search results).
pub struct UnitCard {
    pub slug: String,
    pub title: String,
    pub published_at: chrono::NaiveDate,
    pub tags: Vec<String>,
}

/// Full published unit for the detail page.
pub struct UnitPageData {
    pub slug: String,
    pub title: String,
    pub published_at: chrono::NaiveDate,
    pub tags: Vec<String>,
    pub rendered_html: String,
    pub lang: String,
}

/// One search result (spec §5.2: FTS, both configs, ts_rank order).
pub struct SearchHit {
    pub kind: String,
    pub slug: String,
    pub lang: String,
    pub title: String,
    pub published_at: chrono::NaiveDate,
}

/// Blog Atom entry source (spec §4: blog RSS/Atom).
pub struct FeedEntry {
    pub slug: String,
    pub title: String,
    pub published_at: chrono::NaiveDate,
    pub updated_at: chrono::DateTime<chrono::Utc>,
}

/// Published units of one kind+lang, newest first; `tag` narrows (spec §4).
pub async fn list_published(
    pool: &PgPool,
    kind: &str,
    lang: &str,
    tag: Option<&str>,
    limit: i64,
) -> Result<Vec<UnitCard>, sqlx::Error> {
    let rows: Vec<(String, String, chrono::NaiveDate, Vec<String>)> = sqlx::query_as(
        "SELECT slug, title, published_at, tags FROM units \
         WHERE kind = $1 AND lang = $2 AND NOT draft \
           AND ($3::text IS NULL OR $3 = ANY(tags)) \
         ORDER BY published_at DESC, title ASC LIMIT $4",
    )
    .bind(kind)
    .bind(lang)
    .bind(tag)
    .bind(limit)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(slug, title, published_at, tags)| UnitCard {
            slug,
            title,
            published_at,
            tags,
        })
        .collect())
}

pub async fn get_published(
    pool: &PgPool,
    kind: &str,
    slug: &str,
    lang: &str,
) -> Result<Option<UnitPageData>, sqlx::Error> {
    let row: Option<(
        String,
        String,
        chrono::NaiveDate,
        Vec<String>,
        String,
        String,
    )> = sqlx::query_as(
        "SELECT slug, title, published_at, tags, rendered_html, lang FROM units \
         WHERE kind = $1 AND slug = $2 AND lang = $3 AND NOT draft",
    )
    .bind(kind)
    .bind(slug)
    .bind(lang)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(
        |(slug, title, published_at, tags, rendered_html, lang)| UnitPageData {
            slug,
            title,
            published_at,
            tags,
            rendered_html,
            lang,
        },
    ))
}

/// Cheap existence probe — used for the language-switcher/hreflang pair.
pub async fn published_exists(
    pool: &PgPool,
    kind: &str,
    slug: &str,
    lang: &str,
) -> Result<bool, sqlx::Error> {
    let row: Option<(i32,)> = sqlx::query_as(
        "SELECT 1 FROM units WHERE kind = $1 AND slug = $2 AND lang = $3 AND NOT draft",
    )
    .bind(kind)
    .bind(slug)
    .bind(lang)
    .fetch_optional(pool)
    .await?;
    Ok(row.is_some())
}

/// Spec §5.2: normalize the term in BOTH configs, match either, rank with
/// ts_rank. `lang` narrows to one language when given.
pub async fn search(
    pool: &PgPool,
    q: &str,
    lang: Option<&str>,
) -> Result<Vec<SearchHit>, sqlx::Error> {
    let rows: Vec<(String, String, String, String, chrono::NaiveDate)> = sqlx::query_as(
        "SELECT kind, slug, lang, title, published_at FROM units \
         WHERE NOT draft \
           AND (tsv @@ plainto_tsquery('french'::regconfig, $1) \
             OR tsv @@ plainto_tsquery('english'::regconfig, $1)) \
           AND ($2::text IS NULL OR lang = $2) \
         ORDER BY GREATEST( \
             ts_rank(tsv, plainto_tsquery('french'::regconfig, $1)), \
             ts_rank(tsv, plainto_tsquery('english'::regconfig, $1))) DESC, \
           published_at DESC \
         LIMIT 50",
    )
    .bind(q)
    .bind(lang)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(kind, slug, lang, title, published_at)| SearchHit {
            kind,
            slug,
            lang,
            title,
            published_at,
        })
        .collect())
}

/// Blog-only feed entries, newest first (spec §4).
pub async fn recent_for_feed(
    pool: &PgPool,
    lang: &str,
    limit: i64,
) -> Result<Vec<FeedEntry>, sqlx::Error> {
    let rows: Vec<(
        String,
        String,
        chrono::NaiveDate,
        chrono::DateTime<chrono::Utc>,
    )> = sqlx::query_as(
        "SELECT slug, title, published_at, updated_at FROM units \
             WHERE kind = 'blog' AND lang = $1 AND NOT draft \
             ORDER BY published_at DESC LIMIT $2",
    )
    .bind(lang)
    .bind(limit)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(slug, title, published_at, updated_at)| FeedEntry {
            slug,
            title,
            published_at,
            updated_at,
        })
        .collect())
}

/// Stored diagram SVG by content hash (spec §5.3).
pub async fn diagram_svg(pool: &PgPool, hash: &str) -> Result<Option<String>, sqlx::Error> {
    let row: Option<(String,)> = sqlx::query_as("SELECT svg FROM diagrams WHERE hash = $1")
        .bind(hash)
        .fetch_optional(pool)
        .await?;
    Ok(row.map(|(svg,)| svg))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{UnitToStore, upsert_unit};
    use chrono::NaiveDate;

    async fn pool() -> sqlx::PgPool {
        let url = std::env::var("DATABASE_URL").expect("run via `just test-integration`");
        let pool = sqlx::PgPool::connect(&url).await.unwrap();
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

    async fn seed(
        pool: &sqlx::PgPool,
        kind: &str,
        slug: &str,
        lang: &str,
        title: &str,
        day: u32,
        tags: &[String],
        draft: bool,
        html: &str,
    ) {
        upsert_unit(
            pool,
            &UnitToStore {
                source_path: &format!("{kind}/{slug}/index.md"),
                kind,
                slug,
                lang,
                title,
                published_at: NaiveDate::from_ymd_opt(2026, 8, day).unwrap(),
                tags,
                draft,
                content_hash: &format!("h-{slug}-{lang}"),
                lang_hash: "lh",
                rendered_html: html,
                body_source: title,
                diagram_hashes: &[],
                images: &[],
            },
            &[],
        )
        .await
        .unwrap();
    }

    fn tags(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[tokio::test]
    #[ignore = "requires `just dev-infra && just db-reset`"]
    async fn list_published_filters_kind_lang_draft_and_orders() {
        let pool = pool().await;
        seed(
            &pool,
            "blog",
            "newer",
            "fr",
            "Newer",
            2,
            &[],
            false,
            "<p>a</p>",
        )
        .await;
        seed(
            &pool,
            "blog",
            "older",
            "fr",
            "Older",
            1,
            &[],
            false,
            "<p>b</p>",
        )
        .await;
        seed(
            &pool,
            "blog",
            "en-one",
            "en",
            "En",
            3,
            &[],
            false,
            "<p>c</p>",
        )
        .await;
        seed(&pool, "docs", "doc", "fr", "Doc", 4, &[], false, "<p>d</p>").await;
        seed(&pool, "blog", "wip", "fr", "WIP", 5, &[], true, "<p>e</p>").await;
        let list = list_published(&pool, "blog", "fr", None, 100)
            .await
            .unwrap();
        let slugs: Vec<&str> = list.iter().map(|u| u.slug.as_str()).collect();
        assert_eq!(
            slugs,
            ["newer", "older"],
            "kind+lang filtered, drafts gone, date DESC"
        );
    }

    #[tokio::test]
    #[ignore = "requires `just dev-infra && just db-reset`"]
    async fn list_published_filters_by_tag() {
        let pool = pool().await;
        let rust = tags(&["rust", "web"]);
        let art = tags(&["art"]);
        seed(&pool, "blog", "a", "fr", "A", 1, &rust, false, "<p/>").await;
        seed(&pool, "blog", "b", "fr", "B", 2, &art, false, "<p/>").await;
        let list = list_published(&pool, "blog", "fr", Some("rust"), 100)
            .await
            .unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].slug, "a");
    }

    #[tokio::test]
    #[ignore = "requires `just dev-infra && just db-reset`"]
    async fn list_published_respects_limit() {
        let pool = pool().await;
        seed(&pool, "blog", "a", "fr", "A", 1, &[], false, "<p/>").await;
        seed(&pool, "blog", "b", "fr", "B", 2, &[], false, "<p/>").await;
        assert_eq!(
            list_published(&pool, "blog", "fr", None, 1)
                .await
                .unwrap()
                .len(),
            1
        );
    }

    #[tokio::test]
    #[ignore = "requires `just dev-infra && just db-reset`"]
    async fn get_published_returns_unit_and_excludes_drafts() {
        let pool = pool().await;
        seed(
            &pool,
            "blog",
            "post",
            "fr",
            "Post",
            1,
            &tags(&["t"]),
            false,
            "<p>body</p>",
        )
        .await;
        seed(
            &pool,
            "blog",
            "secret",
            "fr",
            "Secret",
            2,
            &[],
            true,
            "<p>x</p>",
        )
        .await;
        let u = get_published(&pool, "blog", "post", "fr")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(u.title, "Post");
        assert_eq!(u.rendered_html, "<p>body</p>");
        assert_eq!(u.tags, vec!["t".to_string()]);
        assert!(
            get_published(&pool, "blog", "secret", "fr")
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            get_published(&pool, "blog", "post", "en")
                .await
                .unwrap()
                .is_none()
        );
        assert!(published_exists(&pool, "blog", "post", "en").await.unwrap() == false);
        assert!(published_exists(&pool, "blog", "post", "fr").await.unwrap());
    }

    #[tokio::test]
    #[ignore = "requires `just dev-infra && just db-reset`"]
    async fn search_matches_both_configs_and_filters_lang() {
        let pool = pool().await;
        seed(
            &pool,
            "blog",
            "fr-post",
            "fr",
            "Les vaches courent",
            1,
            &[],
            false,
            "<p>les vaches courent aujourd'hui</p>",
        )
        .await;
        seed(
            &pool,
            "blog",
            "en-post",
            "en",
            "Cows running",
            2,
            &[],
            false,
            "<p>cows running today</p>",
        )
        .await;
        // "courent" exists only in the french unit; "running" stems in english only.
        let hits = search(&pool, "courent", None).await.unwrap();
        assert_eq!(hits.iter().filter(|h| h.slug == "fr-post").count(), 1);
        let hits = search(&pool, "running", None).await.unwrap();
        assert!(hits.iter().any(|h| h.slug == "en-post"));
        assert!(!hits.iter().any(|h| h.slug == "fr-post"));
        let hits = search(&pool, "running", Some("fr")).await.unwrap();
        assert!(hits.is_empty(), "lang filter narrows results");
        let hits = search(&pool, "vaches", None).await.unwrap();
        assert_eq!(hits[0].lang, "fr", "hit carries lang");
    }

    #[tokio::test]
    #[ignore = "requires `just dev-infra && just db-reset`"]
    async fn recent_for_feed_orders_and_limits_blog_only() {
        let pool = pool().await;
        seed(&pool, "blog", "a", "fr", "A", 1, &[], false, "<p/>").await;
        seed(&pool, "blog", "b", "fr", "B", 2, &[], false, "<p/>").await;
        seed(&pool, "docs", "d", "fr", "D", 3, &[], false, "<p/>").await;
        let feed = recent_for_feed(&pool, "fr", 20).await.unwrap();
        assert_eq!(feed.len(), 2, "docs excluded");
        assert_eq!(feed[0].slug, "b", "newest first");
        assert!(feed[0].updated_at.timestamp() > 0);
        assert_eq!(recent_for_feed(&pool, "fr", 1).await.unwrap().len(), 1);
    }

    #[tokio::test]
    #[ignore = "requires `just dev-infra && just db-reset`"]
    async fn diagram_svg_by_hash() {
        let pool = pool().await;
        sqlx::query("INSERT INTO diagrams (hash, svg) VALUES ('abc', '<svg/>')")
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(
            diagram_svg(&pool, "abc").await.unwrap().as_deref(),
            Some("<svg/>")
        );
        assert_eq!(diagram_svg(&pool, "zzz").await.unwrap(), None);
    }
}
