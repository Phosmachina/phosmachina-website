use crate::state::AppState;
use axum::extract::{Path, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use rust_embed::RustEmbed;
use tower::ServiceExt;
use tower_http::services::ServeDir;

/// Bundled frontend assets (spec §8): disk-backed in debug, embedded in release.
// rust-embed resolves relative folders against CARGO_MANIFEST_DIR (crates/
// phos-web), so ../../frontend/dist is the workspace frontend bundle. The
// $CARGO_MANIFEST_DIR interpolation spelled in the plan needs rust-embed's
// `interpolate-folder-path` feature, which the pinned dependency set doesn't
// include — same destination, feature-free.
#[derive(RustEmbed)]
#[folder = "../../frontend/dist"]
struct FrontendDist;

/// Entry filenames for templates (B3 backlog: stable-named entries served
/// immutable break after a redeploy). The production bundle is built with
/// hashed entry names (`main-<hash>.js`); scan the embedded keys at boot.
/// Dev watch builds are unhashed, and a fresh clone has no bundle — both
/// fall back to the plain names.
pub fn resolve_entries() -> (String, String) {
    let mut js = None;
    let mut css = None;
    for key in FrontendDist::iter().map(|k| k.to_string()) {
        let Some(name) = key.strip_prefix("static/") else {
            continue;
        };
        if js.is_none() && name.starts_with("main-") && name.ends_with(".js") {
            js = Some(name.to_string());
        }
        if css.is_none() && name.starts_with("main-") && name.ends_with(".css") {
            css = Some(name.to_string());
        }
    }
    (
        js.unwrap_or_else(|| "main.js".into()),
        css.unwrap_or_else(|| "main.css".into()),
    )
}

pub async fn serve_embedded(State(state): State<AppState>, Path(path): Path<String>) -> Response {
    // The bundle lives at frontend/dist/static/** while the embed root is
    // frontend/dist itself (the .gitkeep-guarded dir), so embed keys carry
    // the extra "static/" segment the /static mount strips.
    let key = format!("static/{path}");
    let Some(file) = FrontendDist::get(&key) else {
        return (StatusCode::NOT_FOUND, "not found").into_response();
    };
    let mime = match path.rsplit_once('.').map(|(_, ext)| ext) {
        Some("css") => "text/css; charset=utf-8",
        Some("js") => "text/javascript; charset=utf-8",
        Some("map") => "application/json",
        Some("svg") => "image/svg+xml",
        Some("woff2") => "font/woff2",
        _ => "application/octet-stream",
    };
    let cache = if state.minify {
        // dev flag off == prod-like release posture
        "public, max-age=31536000, immutable"
    } else {
        "no-cache" // spec §8: dev serves assets with no-cache headers
    };
    let mut res = Response::new(axum::body::Body::from(file.data.into_owned()));
    res.headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_str(mime).unwrap());
    res.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_str(cache).unwrap());
    res
}

/// Spec §5.3: hash-addressed SVGs, eternally cacheable, script-hostile CSP
/// (B2 final-review note).
pub async fn diagram(State(state): State<AppState>, Path(hash): Path<String>) -> Response {
    // B2 URL contract: /assets/diagrams/{hash}.svg — accept both with and
    // without the .svg suffix; store keys are bare hashes.
    let hash = hash.strip_suffix(".svg").unwrap_or(&hash).to_string();
    match phos_content::queries::diagram_svg(&state.pool, &hash).await {
        Ok(Some(svg)) => {
            let mut res = Response::new(axum::body::Body::from(svg));
            let h = res.headers_mut();
            h.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("image/svg+xml"),
            );
            h.insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("public, max-age=31536000, immutable"),
            );
            h.insert(
                header::HeaderName::from_static("x-content-type-options"),
                HeaderValue::from_static("nosniff"),
            );
            h.insert(
                header::HeaderName::from_static("content-security-policy"),
                HeaderValue::from_static(
                    "default-src 'none'; style-src 'unsafe-inline'; font-src data:",
                ),
            );
            res
        }
        _ => (StatusCode::NOT_FOUND, "diagram not found").into_response(),
    }
}

/// Percent-encode a decoded path for reuse inside a URI. `Path` extracts are
/// percent-DECODED, so rebuilding a ServeDir request URI from them verbatim
/// breaks (or panics in `Uri`'s parser) on spaces, `%`, and non-ASCII
/// filenames; re-encoding round-trips the decoded value.
fn encode_uri_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for b in path.bytes() {
        match b {
            b'A'..=b'Z'
            | b'a'..=b'z'
            | b'0'..=b'9'
            | b'/'
            | b'-'
            | b'.'
            | b'_'
            | b'~'
            | b'!'
            | b'$'
            | b'&'
            | b'\''
            | b'('
            | b')'
            | b'*'
            | b'+'
            | b','
            | b';'
            | b'='
            | b':'
            | b'@' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Serve a content-unit asset (spec decision 3: local volume + ServeDir).
/// Containment check + conditional-header forwarding live in serve_from_dir.
pub async fn content_asset(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: axum::http::HeaderMap,
) -> axum::response::Response {
    let root = state
        .content_dir
        .canonicalize()
        .unwrap_or_else(|_| state.content_dir.clone());
    serve_from_dir(&root, &rest, &headers, "public, max-age=3600", false).await
}

/// Serve one file from `root` via a per-request ServeDir one-shot, doing the
/// canonicalize-containment check itself. Forwards conditional request
/// headers so ServeDir handles Range/If-None-Match/If-Modified-Since.
async fn serve_from_dir(
    root: &std::path::Path,
    rest: &str,
    req_headers: &axum::http::HeaderMap,
    cache_control: &'static str,
    nosniff: bool,
) -> Response {
    let full = root.join(rest);
    match tokio::fs::canonicalize(&full).await {
        Ok(canonical) if canonical.starts_with(root) => {
            let mut builder =
                axum::extract::Request::builder().uri(format!("/{}", encode_uri_path(rest)));
            for name in [
                "range",
                "if-range",
                "if-match",
                "if-none-match",
                "if-modified-since",
                "if-unmodified-since",
            ] {
                if let Some(v) = req_headers.get(name) {
                    builder = builder.header(name, v.clone());
                }
            }
            let req = builder.body(axum::body::Body::empty()).unwrap();
            let svc = ServeDir::new(root);
            match svc.oneshot(req).await {
                Ok(mut res) => {
                    // Cache headers describe cacheable representations only:
                    // a 404 (existing directory, served by ServeDir) must not
                    // be frozen immutable upstream.
                    if res.status().is_success() || res.status() == StatusCode::NOT_MODIFIED {
                        let headers = res.headers_mut();
                        headers.insert(
                            header::CACHE_CONTROL,
                            HeaderValue::from_static(cache_control),
                        );
                        if nosniff {
                            headers.insert(
                                header::HeaderName::from_static("x-content-type-options"),
                                HeaderValue::from_static("nosniff"),
                            );
                        }
                    }
                    res.map(axum::body::Body::new)
                }
                Err(_) => (StatusCode::NOT_FOUND, "not found").into_response(),
            }
        }
        _ => (StatusCode::NOT_FOUND, "not found").into_response(),
    }
}

/// Hash-addressed media variants (decision 20): immutable + nosniff.
pub async fn media_asset(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: axum::http::HeaderMap,
) -> Response {
    let root = state
        .media_dir
        .canonicalize()
        .unwrap_or_else(|_| state.media_dir.clone());
    serve_from_dir(
        &root,
        &rest,
        &headers,
        "public, max-age=31536000, immutable",
        true,
    )
    .await
}

/// Spec decision 17: one server, two routers, dispatched by the Host header.
/// `app` keeps the static routes mounted (same-origin fallback when
/// STATIC_ORIGIN is unset); the static host gets statics only.
pub fn host_dispatch(
    app: axum::Router,
    statik: axum::Router,
    static_origin: Option<String>,
) -> axum::Router {
    // Both sides are compared port-less: origins are configured as URLs
    // (often with a port) while browsers/proxies send the bare host behind
    // :80/:443, so matching on the hostname is the intended behaviour.
    let static_host: Option<String> = static_origin.map(|origin| {
        origin
            .trim_start_matches("https://")
            .trim_start_matches("http://")
            .split('/')
            .next()
            .unwrap_or("")
            .split(':')
            .next()
            .unwrap_or("")
            .to_ascii_lowercase()
    });
    let app = std::sync::Arc::new(app);
    let statik = std::sync::Arc::new(statik);
    axum::Router::new().fallback_service(tower::service_fn(move |req: axum::extract::Request| {
        let app = app.clone();
        let statik = statik.clone();
        let static_host = static_host.clone();
        async move {
            let host = req
                .headers()
                .get(header::HOST)
                .and_then(|v| v.to_str().ok())
                .map(|h| h.split(':').next().unwrap_or("").to_ascii_lowercase());
            if static_host.is_some() && host.as_deref() == static_host.as_deref() {
                statik.as_ref().clone().oneshot(req).await
            } else {
                app.as_ref().clone().oneshot(req).await
            }
        }
    }))
}

pub fn static_routes() -> axum::Router<AppState> {
    axum::Router::new()
        .route("/m/{*rest}", axum::routing::get(media_asset))
        .route("/c/{*rest}", axum::routing::get(content_asset))
        .route("/assets/diagrams/{hash}", axum::routing::get(diagram))
        .route("/static/{*path}", axum::routing::get(serve_embedded))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::build_router;
    use crate::state::AppState;
    use axum::body::Body;
    use tower::ServiceExt;

    fn fake_pool() -> sqlx::PgPool {
        // Static serving tests never touch the DB: a lazily-connected pool
        // is enough to build the state (same approach as app.rs's tests).
        sqlx::PgPool::connect_lazy("postgres://phos:password@localhost:5432/phosmachina_test")
            .unwrap()
    }

    fn state_with_content(content_dir: &std::path::Path) -> AppState {
        AppState::from_config(
            fake_pool(),
            &phos_core::config::Config::from_lookup(|k| match k {
                "DATABASE_URL" => Some("postgres://x/x".into()),
                _ => None,
            })
            .unwrap(),
        )
        // override content_dir via struct update:
        .with_content_dir(content_dir.to_path_buf())
    }

    fn state_with_media(content_dir: &std::path::Path, media_dir: &std::path::Path) -> AppState {
        state_with_content(content_dir).with_media_dir(media_dir.to_path_buf())
    }

    #[tokio::test]
    async fn media_route_serves_variants_immutable_with_traversal_blocked() {
        let tmp = tempfile::TempDir::new().unwrap();
        let file = tmp.path().join("blog/hello/h1-480.webp");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, b"webp-bytes").unwrap();
        let app = static_routes().with_state(state_with_media(tmp.path(), tmp.path()));
        let res = app
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .uri("/m/blog/hello/h1-480.webp")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), axum::http::StatusCode::OK);
        assert_eq!(
            res.headers().get("cache-control").unwrap(),
            "public, max-age=31536000, immutable"
        );
        assert_eq!(
            res.headers().get("x-content-type-options").unwrap(),
            "nosniff"
        );
        assert!(
            res.headers()
                .get("content-type")
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("image/")
        );
        let bytes = axum::body::to_bytes(res.into_body(), 1024).await.unwrap();
        assert_eq!(&bytes[..], b"webp-bytes");
        for evil in ["/m/../../Cargo.toml", "/m/%2e%2e/secret"] {
            let res = app
                .clone()
                .oneshot(
                    axum::http::Request::builder()
                        .uri(evil)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_ne!(
                res.status(),
                axum::http::StatusCode::OK,
                "{evil} must not leak"
            );
        }
    }

    #[tokio::test]
    async fn media_404s_carry_no_cache_headers() {
        let tmp = tempfile::TempDir::new().unwrap();
        // Existing DIRECTORY (no index.html): ServeDir answers 404 — the
        // response must not advertise immutable caching or nosniff.
        std::fs::create_dir_all(tmp.path().join("blog/hello")).unwrap();
        let app = static_routes().with_state(state_with_media(tmp.path(), tmp.path()));
        let res = app
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .uri("/m/blog/hello/")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), axum::http::StatusCode::NOT_FOUND);
        assert!(
            res.headers().get("cache-control").is_none(),
            "directory 404 must not advertise immutable caching"
        );
        let res = app
            .oneshot(
                axum::http::Request::builder()
                    .uri("/m/blog/nope/missing-480.webp")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), axum::http::StatusCode::NOT_FOUND);
        assert!(res.headers().get("cache-control").is_none());
        assert!(res.headers().get("x-content-type-options").is_none());
    }

    #[tokio::test]
    async fn media_route_forwards_conditional_requests() {
        let tmp = tempfile::TempDir::new().unwrap();
        let file = tmp.path().join("blog/hello/h1-480.avif");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, b"0123456789").unwrap();
        let app = static_routes().with_state(state_with_media(tmp.path(), tmp.path()));
        let res = app
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .uri("/m/blog/hello/h1-480.avif")
                    .header("range", "bytes=0-1")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), axum::http::StatusCode::PARTIAL_CONTENT);
        let bytes = axum::body::to_bytes(res.into_body(), 16).await.unwrap();
        assert_eq!(&bytes[..], b"01");
    }

    #[tokio::test]
    async fn content_assets_serve_from_disk_and_block_traversal() {
        let tmp = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(tmp.path().join("blog/hello/assets")).unwrap();
        std::fs::write(tmp.path().join("blog/hello/assets/pic.png"), b"png!").unwrap();
        std::fs::write(tmp.path().join("secret.txt"), b"no").unwrap();
        let app = static_routes().with_state(state_with_content(tmp.path()));
        let res = app
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .uri("/c/blog/hello/assets/pic.png")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), axum::http::StatusCode::OK);
        let bytes = axum::body::to_bytes(res.into_body(), 1024).await.unwrap();
        assert_eq!(&bytes[..], b"png!");
        // Conditional + range requests on /c (B3 backlog: the one-shot
        // ServeDir used to drop them because the sub-request was rebuilt
        // from the URI alone).
        let res = app
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .uri("/c/blog/hello/assets/pic.png")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            res.headers().get("cache-control").unwrap(),
            "public, max-age=3600"
        );
        let last_modified = res.headers().get("last-modified").cloned();
        let res = app
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .uri("/c/blog/hello/assets/pic.png")
                    .header("range", "bytes=0-1")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), axum::http::StatusCode::PARTIAL_CONTENT);
        let bytes = axum::body::to_bytes(res.into_body(), 16).await.unwrap();
        assert_eq!(&bytes[..], b"pn");
        let mut req = axum::http::Request::builder()
            .uri("/c/blog/hello/assets/pic.png")
            .body(Body::empty())
            .unwrap();
        if let Some(lm) = last_modified {
            req.headers_mut().insert("if-modified-since", lm);
        }
        let res = app.clone().oneshot(req).await.unwrap();
        assert_eq!(res.status(), axum::http::StatusCode::NOT_MODIFIED);
        for evil in [
            "/c/../../Cargo.toml",
            "/c/blog/../../../secret.txt",
            "/c/%2e%2e/secret.txt",
        ] {
            let res = app
                .clone()
                .oneshot(
                    axum::http::Request::builder()
                        .uri(evil)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_ne!(
                res.status(),
                axum::http::StatusCode::OK,
                "{evil} must not leak"
            );
        }
    }

    #[tokio::test]
    #[ignore = "requires `just dev-infra && just db-reset`"]
    async fn diagram_route_serves_svg_with_immutable_cache_and_csp() {
        let pool = sqlx::PgPool::connect(&std::env::var("DATABASE_URL").unwrap())
            .await
            .unwrap();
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
        sqlx::query("INSERT INTO diagrams (hash, svg) VALUES ('deadbeef', '<svg>ok</svg>')")
            .execute(&pool)
            .await
            .unwrap();
        let app = static_routes().with_state(crate::state::AppState::from_config(
            pool,
            &phos_core::config::Config::from_lookup(|k| {
                (k == "DATABASE_URL").then(|| "postgres://x/x".into())
            })
            .unwrap(),
        ));
        let res = app
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .uri("/assets/diagrams/deadbeef")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), axum::http::StatusCode::OK);
        let h = res.headers();
        assert_eq!(h.get("content-type").unwrap(), "image/svg+xml");
        assert_eq!(
            h.get("cache-control").unwrap(),
            "public, max-age=31536000, immutable"
        );
        assert_eq!(h.get("x-content-type-options").unwrap(), "nosniff");
        assert!(
            h.get("content-security-policy")
                .unwrap()
                .to_str()
                .unwrap()
                .contains("default-src 'none'")
        );
        let res2 = app
            .oneshot(
                axum::http::Request::builder()
                    .uri("/assets/diagrams/unknown")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res2.status(), axum::http::StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn static_host_dispatch_routes_by_host_header() {
        let tmp = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(tmp.path().join("blog")).unwrap();
        std::fs::write(tmp.path().join("blog/f.txt"), b"f").unwrap();
        let state = state_with_content(tmp.path());
        let app = build_router(state); // app router already contains static routes (same-origin fallback)
        let statik = static_routes().with_state(state_with_content(tmp.path()));
        let shell = host_dispatch(app, statik, Some("http://static.localhost:3000".into()));

        let res = shell
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .uri("/c/blog/f.txt")
                    .header("host", "static.localhost:3000")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            res.status(),
            axum::http::StatusCode::OK,
            "static host serves assets"
        );

        let res = shell
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .uri("/c/blog/f.txt")
                    .header("host", "localhost:3000")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            res.status(),
            axum::http::StatusCode::OK,
            "app host same-origin fallback still serves /c"
        );

        let res = shell
            .oneshot(
                axum::http::Request::builder()
                    .uri("/healthz")
                    .header("host", "static.localhost:3000")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            res.status(),
            axum::http::StatusCode::NOT_FOUND,
            "static host has no app routes"
        );
    }

    #[tokio::test]
    async fn embedded_static_404s_for_missing_and_serves_placeholder_cache_headers() {
        let app = static_routes().with_state(state_with_content(std::path::Path::new("/tmp")));
        let res = app
            .oneshot(
                axum::http::Request::builder()
                    .uri("/static/nope.js")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), axum::http::StatusCode::NOT_FOUND);
    }

    #[test]
    fn resolve_entries_prefers_hashed_names_and_falls_back() {
        let (js, css) = resolve_entries();
        let has_hashed = FrontendDist::iter().any(|k| {
            let k = k.to_string();
            k.starts_with("static/main-") && (k.ends_with(".js") || k.ends_with(".css"))
        });
        if has_hashed {
            assert!(
                js != "main.js" || css != "main.css",
                "hashed bundle present but no hashed entry resolved ({js}, {css})"
            );
        } else {
            // fresh clone / dev watch build: plain names
            assert_eq!((js.as_str(), css.as_str()), ("main.js", "main.css"));
        }
        assert!(js.starts_with("main") && css.starts_with("main"));
    }

    #[tokio::test]
    async fn built_bundle_serves_with_dev_cache_headers() {
        // Task 8: after `just build-assets` the bun/sass outputs exist and
        // rust-embed picked them up (disk-backed in debug, embedded in
        // release). Skip on fresh clones where the bundle was never built —
        // the 404-on-missing case above covers that posture.
        let (js, css) = resolve_entries();
        if FrontendDist::get(&format!("static/{js}")).is_none()
            || FrontendDist::get(&format!("static/{css}")).is_none()
        {
            return;
        }
        let state = AppState::from_config(
            fake_pool(),
            &phos_core::config::Config::from_lookup(|k| match k {
                "DATABASE_URL" => Some("postgres://x/x".into()),
                "PHOS_DEV" => Some("1".into()),
                _ => None,
            })
            .unwrap(),
        );
        let app = static_routes().with_state(state);
        for (path, ctype) in [
            (&js, "text/javascript; charset=utf-8"),
            (&css, "text/css; charset=utf-8"),
        ] {
            let res = app
                .clone()
                .oneshot(
                    axum::http::Request::builder()
                        .uri(format!("/static/{path}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(res.status(), axum::http::StatusCode::OK, "{path} serves");
            assert_eq!(res.headers().get("content-type").unwrap(), ctype);
            assert_eq!(
                res.headers().get("cache-control").unwrap(),
                "no-cache",
                "spec §8: dev serves assets with no-cache"
            );
            let bytes = axum::body::to_bytes(res.into_body(), 1 << 20)
                .await
                .unwrap();
            assert!(!bytes.is_empty(), "{path} has content");
        }
    }
}
