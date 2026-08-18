use crate::state::AppState;
use axum::extract::{Request, State};
use axum::middleware::{self, Next};
use axum::response::{Html, Response};
use tower_http::trace::TraceLayer;

pub async fn migrate(pool: &sqlx::PgPool) -> anyhow::Result<()> {
    sqlx::migrate!("./migrations").run(pool).await?;
    Ok(())
}

async fn healthz() -> &'static str {
    "ok"
}

async fn index() -> Html<&'static str> {
    // Pretty on purpose: the minify middleware's tests rely on comments and
    // indentation being present in dev mode. NOT a design (spec §2).
    Html(
        "<!doctype html>\n<html lang=\"en\">\n  <head>\n    <meta charset=\"utf-8\">\n    <title>Phosmachina</title>\n  </head>\n  <body>\n    <h1>Phosmachina</h1>\n    <!-- NOT a design (spec §2): pages land in plan B3 -->\n    <p>Website skeleton.</p>\n  </body>\n</html>\n",
    )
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
    axum::Router::<AppState>::new()
        .route("/", axum::routing::get(index))
        .route("/healthz", axum::routing::get(healthz))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            minify_html_mw,
        ))
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::AppState;
    use axum::http::StatusCode;
    use tower::ServiceExt; // for oneshot

    async fn get(path: &str, minify: bool) -> axum::response::Response {
        let state = AppState::new(fake_pool(), minify);
        build_router(state)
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
        // Router layout doesn't touch the DB for /healthz and /; tests use a
        // disconnected pool — connecting is not required until DB integration
        // tests (see ignored tests below).
        sqlx::PgPool::connect_lazy("postgres://phos:password@localhost:5432/phosmachina_test")
            .unwrap()
    }

    #[tokio::test]
    async fn healthz_returns_ok() {
        let res = get("/healthz", false).await;
        assert_eq!(res.status(), StatusCode::OK);
        let body = axum::body::to_bytes(res.into_body(), 1024).await.unwrap();
        assert_eq!(&body[..], b"ok");
    }

    #[tokio::test]
    async fn root_serves_pretty_html_in_dev_mode() {
        let res = get("/", false).await;
        assert_eq!(res.status(), StatusCode::OK);
        let body = axum::body::to_bytes(res.into_body(), 64 * 1024)
            .await
            .unwrap();
        let html = std::str::from_utf8(&body).unwrap();
        assert!(html.contains("Phosmachina"));
        assert!(html.contains("NOT a design"));
        assert!(html.contains("<!--")); // comments kept when minify is off
    }

    #[tokio::test]
    async fn root_serves_minified_html_when_enabled() {
        let pretty = {
            let res = get("/", false).await;
            std::str::from_utf8(
                &axum::body::to_bytes(res.into_body(), 64 * 1024)
                    .await
                    .unwrap(),
            )
            .unwrap()
            .to_string()
        };
        let res = get("/", true).await;
        assert_eq!(res.status(), StatusCode::OK);
        let body = axum::body::to_bytes(res.into_body(), 64 * 1024)
            .await
            .unwrap();
        let html = std::str::from_utf8(&body).unwrap();
        assert!(html.contains("Phosmachina"));
        assert!(!html.contains("<!--")); // comments stripped (spec decision 16)
        assert!(html.len() < pretty.len());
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
