use crate::{pages, state::AppState, static_files};
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::middleware::{self, Next};
use axum::response::Response;
use tower_http::trace::TraceLayer;

pub async fn migrate(pool: &sqlx::PgPool) -> anyhow::Result<()> {
    sqlx::migrate!("./migrations").run(pool).await?;
    Ok(())
}

/// DB-aware liveness (spec §11): `SELECT 1` inside a 2s budget. 200 `ok`
/// when the pool answers, 503 `db unavailable` otherwise (timeout or error).
async fn healthz(State(state): State<AppState>) -> Response {
    use axum::response::IntoResponse as _;
    match tokio::time::timeout(
        std::time::Duration::from_secs(2),
        sqlx::query("SELECT 1").execute(&state.pool),
    )
    .await
    {
        Ok(Ok(_)) => (StatusCode::OK, "ok").into_response(),
        Ok(Err(e)) => {
            tracing::warn!("healthz: db query failed: {e}");
            (StatusCode::SERVICE_UNAVAILABLE, "db unavailable").into_response()
        }
        Err(_) => {
            tracing::warn!("healthz: db query timed out after 2s");
            (StatusCode::SERVICE_UNAVAILABLE, "db unavailable").into_response()
        }
    }
}

/// Spec decision 16: minify every text/html response when not in dev mode.
/// Non-HTML responses pass through untouched; if the body cannot be read
/// (already consumed or oversized), the original headers are kept but the
/// body is replaced with an empty one rather than failing the request.
async fn minify_html_mw(State(state): State<AppState>, request: Request, next: Next) -> Response {
    let response = next.run(request).await;
    if !state.minify {
        return response;
    }
    let is_html = response
        .headers()
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("text/html"));
    if !is_html {
        return response;
    }
    let (mut parts, body) = response.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, 4 * 1024 * 1024).await else {
        // Body already consumed or oversized: nothing we can minify safely.
        tracing::warn!("html body read failed past minify middleware; serving empty body");
        parts.headers.remove(axum::http::header::CONTENT_LENGTH);
        return Response::from_parts(parts, axum::body::Body::empty());
    };
    let cfg = minify_html::Cfg {
        keep_comments: false,
        ..Default::default()
    };
    let minified = minify_html::minify(&bytes, &cfg);
    // The body length changed: drop any stale content-length so hyper
    // recomputes it from the new body.
    parts.headers.remove(axum::http::header::CONTENT_LENGTH);
    Response::from_parts(parts, axum::body::Body::from(minified))
}

pub fn build_router(state: AppState) -> axum::Router {
    let mut router = axum::Router::<AppState>::new()
        .route("/", axum::routing::get(pages::root))
        .route("/fr", axum::routing::get(pages::home))
        .route("/fr/", axum::routing::get(pages::home))
        .route("/en", axum::routing::get(pages::home))
        .route("/en/", axum::routing::get(pages::home))
        .route("/fr/blog", axum::routing::get(pages::blog_list))
        .route("/en/blog", axum::routing::get(pages::blog_list))
        .route("/fr/blog/tag/{tag}", axum::routing::get(pages::blog_tag))
        .route("/en/blog/tag/{tag}", axum::routing::get(pages::blog_tag))
        // Atom feed (spec §4): axum 0.8's static segment beats the {slug}
        // param regardless of order; kept adjacent to the blog routes for
        // readability.
        .route("/fr/blog/feed.xml", axum::routing::get(pages::feed))
        .route("/en/blog/feed.xml", axum::routing::get(pages::feed))
        .route("/fr/blog/{slug}", axum::routing::get(pages::blog_unit))
        .route("/en/blog/{slug}", axum::routing::get(pages::blog_unit))
        .route("/fr/docs", axum::routing::get(pages::docs_list))
        .route("/en/docs", axum::routing::get(pages::docs_list))
        .route("/fr/docs/{slug}", axum::routing::get(pages::docs_unit))
        .route("/en/docs/{slug}", axum::routing::get(pages::docs_unit))
        .route("/fr/art", axum::routing::get(pages::art_list))
        .route("/en/art", axum::routing::get(pages::art_list))
        .route("/fr/search", axum::routing::get(pages::search_page))
        .route("/en/search", axum::routing::get(pages::search_page))
        .route("/healthz", axum::routing::get(healthz))
        .fallback(pages::fallback_404)
        // Static families ride on the app router too (spec §5.4): when
        // STATIC_ORIGIN is unset everything is same-origin.
        .merge(static_files::static_routes());
    for lang in [phos_core::Lang::Fr, phos_core::Lang::En] {
        let path = pages::unit_path(&lang, "blog", pages::FEED_SLUG);
        router = router.route(&path, axum::routing::get(pages::feed_named_post));
    }
    // The B1 placeholder index is gone; the minify middleware contract keeps
    // its own fixture instead. NOT a design (spec §2).
    #[cfg(test)]
    {
        router = router.route(
            "/__minify_fixture",
            axum::routing::get(|| async {
                axum::response::Html("  <p>pretty</p>  \n<!-- keep me out -->  ")
            }),
        );
    }
    router
        .layer(middleware::from_fn_with_state(
            state.clone(),
            minify_html_mw,
        ))
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}

/// Full assembly (spec §5.4): page router (with statics mounted same-origin)
/// dispatched against a static-only router when STATIC_ORIGIN is configured.
pub fn host_router(state: AppState) -> axum::Router {
    let static_origin = state.static_origin.clone();
    let statik = static_files::static_routes().with_state(state.clone());
    let app = build_router(state);
    static_files::host_dispatch(app, statik, static_origin)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::AppState;
    use axum::http::StatusCode;
    use tower::ServiceExt; // for oneshot

    async fn get(path: &str, minify: bool) -> axum::response::Response {
        let cfg = phos_core::config::Config::from_lookup(|k| match k {
            "DATABASE_URL" => {
                Some("postgres://phos:password@localhost:5432/phosmachina_test".into())
            }
            "PHOS_DEV" => Some(if minify { "0" } else { "1" }.into()),
            _ => None,
        })
        .unwrap();
        build_router(AppState::from_config(fake_pool(), &cfg))
            .oneshot(
                axum::http::Request::builder()
                    .uri(path)
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap()
    }

    fn fake_pool() -> sqlx::PgPool {
        // Routes driven through get() (root redirect, minify fixture) never
        // query the pool; /healthz does hit the DB, but its tests build
        // dedicated pools themselves — connecting is not required until the
        // DB integration tests below.
        sqlx::PgPool::connect_lazy("postgres://phos:password@localhost:5432/phosmachina_test")
            .unwrap()
    }

    #[tokio::test]
    async fn healthz_503s_when_db_is_unreachable() {
        // Port 1 on loopback refuses instantly — deterministic without any
        // running Postgres (Docker-free gate).
        let cfg = phos_core::config::Config::from_lookup(|k| match k {
            "DATABASE_URL" => Some("postgres://phos:password@127.0.0.1:1/x".into()),
            "PHOS_DEV" => Some("1".into()),
            _ => None,
        })
        .unwrap();
        let pool = sqlx::PgPool::connect_lazy(&cfg.database_url).unwrap();
        let app = build_router(AppState::from_config(pool, &cfg));
        let res = app
            .oneshot(
                axum::http::Request::builder()
                    .uri("/healthz")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body = axum::body::to_bytes(res.into_body(), 64).await.unwrap();
        assert_eq!(&body[..], b"db unavailable");
    }

    #[tokio::test]
    #[ignore = "requires `just dev-infra && just db-reset`"]
    async fn healthz_200s_with_live_db() {
        let pool = sqlx::PgPool::connect_lazy(&std::env::var("DATABASE_URL").unwrap()).unwrap();
        let app = build_router(test_state(pool));
        let res = app.oneshot(req_uri("/healthz")).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let body = axum::body::to_bytes(res.into_body(), 64).await.unwrap();
        assert_eq!(&body[..], b"ok");
    }

    #[tokio::test]
    async fn root_redirect_sets_vary_accept_language() {
        let res = get("/", false).await;
        assert_eq!(res.status(), StatusCode::FOUND);
        assert_eq!(res.headers().get("vary").unwrap(), "Accept-Language");
    }

    #[tokio::test]
    async fn fixture_serves_pretty_html_in_dev_mode() {
        let res = get("/__minify_fixture", false).await;
        assert_eq!(res.status(), StatusCode::OK);
        let body = axum::body::to_bytes(res.into_body(), 64 * 1024)
            .await
            .unwrap();
        let html = std::str::from_utf8(&body).unwrap();
        assert!(html.contains("pretty"));
        assert!(html.contains("<!--")); // comments kept when minify is off
    }

    #[tokio::test]
    async fn fixture_serves_minified_html_when_enabled() {
        let pretty = {
            let res = get("/__minify_fixture", false).await;
            std::str::from_utf8(
                &axum::body::to_bytes(res.into_body(), 64 * 1024)
                    .await
                    .unwrap(),
            )
            .unwrap()
            .to_string()
        };
        let res = get("/__minify_fixture", true).await;
        assert_eq!(res.status(), StatusCode::OK);
        let body = axum::body::to_bytes(res.into_body(), 64 * 1024)
            .await
            .unwrap();
        let html = std::str::from_utf8(&body).unwrap();
        assert!(html.contains("pretty"));
        assert!(!html.contains("<!--")); // comments stripped (spec decision 16)
        assert!(html.len() < pretty.len());
    }

    async fn seed_unit(
        pool: &sqlx::PgPool,
        kind: &str,
        slug: &str,
        lang: &str,
        title: &str,
        day: u32,
        tags: &[&str],
        draft: bool,
    ) {
        use phos_content::store::{UnitToStore, upsert_unit};
        let tags: Vec<String> = tags.iter().map(|s| s.to_string()).collect();
        upsert_unit(
            pool,
            &UnitToStore {
                // The lang suffix keeps the fr and en seeds of one slug from
                // colliding on the units.source_path UNIQUE key (the brief's
                // `{kind}/{slug}/index.md` made the second upsert overwrite
                // the first, so /fr/blog never listed the French post).
                source_path: &format!("{kind}/{slug}/index.{lang}.md"),
                kind,
                slug,
                lang,
                title,
                published_at: chrono::NaiveDate::from_ymd_opt(2026, 8, day).unwrap(),
                tags: &tags,
                draft,
                content_hash: &format!("h{slug}{lang}"),
                lang_hash: "lh",
                rendered_html: &format!("<p>body of {title}</p>"),
                body_source: title,
                diagram_hashes: &[],
                images: &[],
            },
            &[],
        )
        .await
        .unwrap();
    }

    fn test_state(pool: sqlx::PgPool) -> AppState {
        AppState::from_config(
            pool,
            &phos_core::config::Config::from_lookup(|k| match k {
                "DATABASE_URL" => Some("postgres://x/x".to_string()),
                // Dev mode: pages serve pretty HTML so body assertions see
                // the template output verbatim (minify-html rewrites
                // attribute quoting, which would break e.g. `lang="en"`).
                "PHOS_DEV" => Some("1".to_string()),
                _ => None,
            })
            .unwrap(),
        )
    }

    fn req_uri(uri: &str) -> axum::http::Request<axum::body::Body> {
        axum::http::Request::builder()
            .uri(uri)
            .body(axum::body::Body::empty())
            .unwrap()
    }

    async fn body_str(res: axum::response::Response) -> String {
        std::str::from_utf8(
            &axum::body::to_bytes(res.into_body(), 1 << 20)
                .await
                .unwrap(),
        )
        .unwrap()
        .to_string()
    }

    #[tokio::test]
    #[ignore = "requires `just dev-infra && just db-reset`"]
    async fn pages_serve_fr_and_en_with_drafts_hidden() {
        let url = std::env::var("DATABASE_URL").unwrap();
        let pool = sqlx::PgPool::connect(&url).await.unwrap();
        for t in [
            "DELETE FROM unit_diagrams",
            "DELETE FROM units",
            "DELETE FROM diagrams",
        ] {
            sqlx::query(t).execute(&pool).await.unwrap();
        }
        seed_unit(
            &pool,
            "blog",
            "hello",
            "fr",
            "Salut le monde",
            17,
            &["rust"],
            false,
        )
        .await;
        seed_unit(
            &pool,
            "blog",
            "hello",
            "en",
            "Hello world",
            17,
            &["rust"],
            false,
        )
        .await;
        seed_unit(&pool, "blog", "wip", "fr", "WIP", 18, &[], true).await;

        let app = build_router(test_state(pool));
        let get = |uri: &'static str| {
            let app = app.clone();
            async move { app.oneshot(req_uri(uri)).await.unwrap() }
        };

        let res = get("/").await;
        assert_eq!(res.status(), StatusCode::FOUND);
        assert_eq!(res.headers().get("location").unwrap(), "/fr/");

        let res = get("/fr/blog").await;
        assert_eq!(res.status(), StatusCode::OK);
        let body = body_str(res).await;
        assert!(body.contains("Salut le monde"));
        assert!(!body.contains("WIP"), "drafts never listed");
        // Language switcher: each link carries its own href + hreflang.
        assert!(body.contains("href=\"/fr/\" hreflang=\"fr\""));
        assert!(body.contains("href=\"/en/\" hreflang=\"en\""));

        let res = get("/en/blog/hello").await;
        assert_eq!(res.status(), StatusCode::OK);
        let body = body_str(res).await;
        assert!(body.contains("Hello world"));
        assert!(body.contains("lang=\"en\""));
        assert!(body.contains("href=\"/fr/\" hreflang=\"fr\""));
        assert!(body.contains("href=\"/en/\" hreflang=\"en\""));

        assert_eq!(get("/fr/blog/wip").await.status(), StatusCode::NOT_FOUND);
        assert_eq!(get("/en/blog/hello").await.status(), StatusCode::OK);
        assert_eq!(
            get("/de/blog").await.status(),
            StatusCode::NOT_FOUND,
            "unknown prefix"
        );
        assert_eq!(get("/fr/blog/nope").await.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    #[ignore = "requires `just dev-infra && just db-reset`"]
    async fn root_honours_accept_language() {
        let pool = sqlx::PgPool::connect_lazy(&std::env::var("DATABASE_URL").unwrap()).unwrap();
        let app = build_router(test_state(pool));
        let res = app
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .uri("/")
                    .header("accept-language", "en-CA,en;q=0.9")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.headers().get("location").unwrap(), "/en/");
    }

    #[tokio::test]
    #[ignore = "requires `just dev-infra && just db-reset`"]
    async fn search_page_finds_and_filters() {
        let url = std::env::var("DATABASE_URL").unwrap();
        let pool = sqlx::PgPool::connect(&url).await.unwrap();
        for t in [
            "DELETE FROM unit_diagrams",
            "DELETE FROM units",
            "DELETE FROM diagrams",
        ] {
            sqlx::query(t).execute(&pool).await.unwrap();
        }
        seed_unit(
            &pool,
            "blog",
            "fr-post",
            "fr",
            "Les vaches courent",
            1,
            &[],
            false,
        )
        .await;
        seed_unit(
            &pool,
            "blog",
            "en-post",
            "en",
            "Cows running",
            2,
            &[],
            false,
        )
        .await;
        let app = build_router(test_state(pool));

        let res = app.clone().oneshot(req_uri("/fr/search")).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let body = body_str(res).await;
        assert!(body.contains("<form"), "empty q renders the form");
        assert!(!body.contains("vaches"));

        let res = app
            .clone()
            .oneshot(req_uri("/fr/search?q=vaches"))
            .await
            .unwrap();
        let body = body_str(res).await;
        assert!(body.contains("Les vaches courent"), "fr query hits fr unit");
        assert!(
            !body.contains("Cows running"),
            "stemming keeps it lang-scoped here"
        );

        let res = app.oneshot(req_uri("/en/search?q=running")).await.unwrap();
        let body = body_str(res).await;
        assert!(body.contains("Cows running"));
    }

    #[tokio::test]
    #[ignore = "requires `just dev-infra && just db-reset`"]
    async fn atom_feed_serves_blog_entries_with_escaping() {
        let url = std::env::var("DATABASE_URL").unwrap();
        let pool = sqlx::PgPool::connect(&url).await.unwrap();
        for t in [
            "DELETE FROM unit_diagrams",
            "DELETE FROM units",
            "DELETE FROM diagrams",
        ] {
            sqlx::query(t).execute(&pool).await.unwrap();
        }
        seed_unit(&pool, "blog", "a", "fr", "Amp & Stuff", 1, &[], false).await;
        seed_unit(&pool, "blog", "b", "en", "English only", 2, &[], false).await;
        seed_unit(&pool, "docs", "d", "fr", "Doc", 3, &[], false).await;
        let app = build_router(test_state(pool));

        let res = app.oneshot(req_uri("/fr/blog/feed.xml")).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        assert!(
            res.headers()
                .get("content-type")
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("application/atom+xml")
        );
        let body = body_str(res).await;
        assert!(
            body.starts_with("<?xml"),
            "got: {}",
            &body[..40.min(body.len())]
        );
        assert!(body.contains("<feed xmlns=\"http://www.w3.org/2005/Atom\" xml:lang=\"fr\">"));
        // askama 0.14's .xml (Html) escaper emits numeric character refs.
        assert!(
            body.contains("<title>Amp &#38; Stuff</title>"),
            "XML-escaped"
        );
        assert!(body.contains("/fr/blog/a</id>") || body.contains("/fr/blog/a"));
        assert_eq!(body.matches("<entry>").count(), 1, "en + docs excluded");
        assert!(!body.contains("English only"));
    }

    #[tokio::test]
    #[ignore = "requires `just dev-infra && just db-reset`"]
    async fn migrations_apply_on_test_db() {
        let url = std::env::var("DATABASE_URL").unwrap();
        let pool = sqlx::PgPool::connect(&url).await.unwrap();
        crate::app::migrate(&pool).await.unwrap();
        // phos-content store integration tests share this DB and may leave
        // rows behind, so assert the table exists rather than that it is empty.
        let units: (Option<String>,) = sqlx::query_as("SELECT to_regclass('public.units')::text")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert!(units.0.is_some(), "units table exists after migrations");
    }
}
