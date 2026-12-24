//! SSR page handlers: Askama templates + phos-content read queries.

use crate::lang::{Lang as PathLang, negotiate_lang, nice_date};
use crate::state::AppState;
use askama::Template;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use phos_content::queries;
use phos_core::Lang;

/// axum 0.8 requires handler error types to implement `IntoResponse`;
/// `anyhow::Error` does not. This wrapper keeps `?` ergonomics via
/// `From<anyhow::Error>` and turns failures into a plain 500.
pub struct ServerError(anyhow::Error);

impl From<anyhow::Error> for ServerError {
    fn from(e: anyhow::Error) -> Self {
        Self(e)
    }
}

impl From<sqlx::Error> for ServerError {
    fn from(e: sqlx::Error) -> Self {
        Self(e.into())
    }
}

impl From<askama::Error> for ServerError {
    fn from(e: askama::Error) -> Self {
        Self(e.into())
    }
}

impl IntoResponse for ServerError {
    fn into_response(self) -> Response {
        tracing::error!("page handler failed: {:#}", self.0);
        (StatusCode::INTERNAL_SERVER_ERROR, "internal server error").into_response()
    }
}

pub struct Ui {
    #[allow(dead_code)] // consumed by Tasks 4-8 (feed, search, JSON-LD)
    pub lang: Lang,
    pub prefix: &'static str,
    pub lang_code: &'static str,
    pub alt_prefix: &'static str,
    pub alt_lang_code: &'static str,
    pub asset_base: String,
    /// Entry filenames from the boot-time bundle scan (B3): hashed in
    /// production, plain `main.js`/`main.css` in dev watch builds.
    pub entry_js: String,
    pub entry_css: String,
    #[allow(dead_code)] // consumed by Tasks 4-8 (feed, search, JSON-LD)
    pub public_origin: String,
}

impl Ui {
    pub fn new(lang: Lang, state: &AppState) -> Self {
        let (prefix, lang_code, alt_prefix, alt_lang_code) = match lang {
            Lang::Fr => ("/fr", "fr", "/en", "en"),
            Lang::En => ("/en", "en", "/fr", "fr"),
        };
        Ui {
            lang,
            prefix,
            lang_code,
            alt_prefix,
            alt_lang_code,
            asset_base: state.asset_base.clone(),
            entry_js: state.entry.0.clone(),
            entry_css: state.entry.1.clone(),
            public_origin: state.public_origin.clone(),
        }
    }
}

/// Minimal per-page i18n wording (identity comes later via POC ports).
pub struct Texts {
    pub recent: String,
    pub no_posts: String,
    pub section: String,
    pub empty: String,
    pub not_found: String,
    pub translation: String,
    pub search_placeholder: String,
    pub search_title: String,
    pub search_go: String,
    pub search_none: String,
}

impl Texts {
    pub fn for_lang(lang: &Lang) -> Self {
        match lang {
            Lang::Fr => Texts {
                recent: "Derniers billets".into(),
                no_posts: "Aucun billet publié en français pour le moment.".into(),
                section: "Blog".into(),
                empty: "Rien ici pour l'instant.".into(),
                not_found: "Page introuvable.".into(),
                translation: "Lire en anglais".into(),
                search_placeholder: "Rechercher…".into(),
                search_title: "Recherche".into(),
                search_go: "Go".into(),
                search_none: "Aucun résultat.".into(),
            },
            Lang::En => Texts {
                recent: "Recent posts".into(),
                no_posts: "No posts in English yet.".into(),
                section: "Blog".into(),
                empty: "Nothing here yet.".into(),
                not_found: "Page not found.".into(),
                translation: "Read in French".into(),
                search_placeholder: "Search…".into(),
                search_title: "Search".into(),
                search_go: "Go".into(),
                search_none: "No results.".into(),
            },
        }
    }
}

// The feed owns /blog/feed.xml. Keep legacy posts reachable without changing
// their stored slug, source path or media URLs.
pub const FEED_SLUG: &str = "feed.xml";

pub fn unit_path(lang: &Lang, kind: &str, slug: &str) -> String {
    let prefix = crate::lang::prefix(lang);
    if kind == "blog" && slug == FEED_SLUG {
        return format!("{prefix}/blog/entry/{slug}");
    }
    format!("{prefix}/{kind}/{slug}")
}

pub struct CardView {
    pub path: String,
    pub title: String,
    pub date: String,
    pub iso: String,
    pub tags: Vec<String>,
}

fn cards(units: Vec<queries::UnitCard>, lang: &Lang, kind: &str) -> Vec<CardView> {
    units
        .into_iter()
        .map(|u| CardView {
            date: nice_date(&u.published_at, lang),
            iso: u.published_at.to_string(),
            path: unit_path(lang, kind, &u.slug),
            title: u.title,
            tags: u.tags,
        })
        .collect()
}

#[derive(Template)]
#[template(path = "home.html")]
pub struct HomePage {
    ui: Ui,
    t: Texts,
    posts: Vec<CardView>,
}

pub async fn home(State(state): State<AppState>, lang: PathLang) -> Result<Response, ServerError> {
    let posts_raw = queries::list_published(&state.pool, "blog", lang.as_str(), None, 5).await?;
    Ok(Html(
        HomePage {
            ui: Ui::new(lang, &state),
            t: Texts::for_lang(&lang),
            posts: cards(posts_raw, &lang, "blog"),
        }
        .render()?,
    )
    .into_response())
}

#[derive(Template)]
#[template(path = "section_list.html")]
pub struct SectionPage {
    ui: Ui,
    t: Texts,
    units: Vec<CardView>,
}

pub async fn section_list_inner(
    state: AppState,
    kind: String,
    tag: Option<String>,
    lang: Lang,
) -> Result<Response, ServerError> {
    let (t_section, empty) = match &lang {
        Lang::Fr => (
            match kind.as_str() {
                "blog" => "Blog",
                "docs" => "Docs",
                _ => "Art",
            }
            .to_string(),
            "Rien ici pour l'instant.".to_string(),
        ),
        Lang::En => (
            match kind.as_str() {
                "blog" => "Blog",
                "docs" => "Docs",
                _ => "Art",
            }
            .to_string(),
            "Nothing here yet.".to_string(),
        ),
    };
    let mut texts = Texts::for_lang(&lang);
    texts.section = t_section;
    texts.empty = empty;
    let units_raw =
        queries::list_published(&state.pool, &kind, lang.as_str(), tag.as_deref(), 1000).await?;
    Ok(Html(
        SectionPage {
            ui: Ui::new(lang, &state),
            t: texts,
            units: cards(units_raw, &lang, &kind),
        }
        .render()?,
    )
    .into_response())
}

// Thin route wrappers — kind baked in, tag from the path when present:
pub async fn blog_list(State(s): State<AppState>, l: PathLang) -> Result<Response, ServerError> {
    section_list_inner(s, "blog".into(), None, l).await
}
pub async fn docs_list(State(s): State<AppState>, l: PathLang) -> Result<Response, ServerError> {
    section_list_inner(s, "docs".into(), None, l).await
}
pub async fn art_list(State(s): State<AppState>, l: PathLang) -> Result<Response, ServerError> {
    section_list_inner(s, "art".into(), None, l).await
}
pub async fn blog_tag(
    State(s): State<AppState>,
    Path(tag): Path<String>,
    l: PathLang,
) -> Result<Response, ServerError> {
    section_list_inner(s, "blog".into(), Some(tag), l).await
}

pub struct UnitView {
    pub title: String,
    pub date: String,
    pub iso: String,
    pub tags: Vec<String>,
    pub body: String,
}

#[derive(Template)]
#[template(path = "unit.html")]
pub struct UnitPage {
    ui: Ui,
    t: Texts,
    u: UnitView,
    alt_url: Option<String>,
    alt_code: &'static str,
}

pub async fn unit_page_inner(
    state: AppState,
    kind: &str,
    slug: String,
    lang: Lang,
) -> Result<Response, ServerError> {
    let Some(u) = queries::get_published(&state.pool, kind, &slug, lang.as_str()).await? else {
        return Ok(not_found(&state, lang).into_response());
    };
    let other = match lang {
        Lang::Fr => Lang::En,
        Lang::En => Lang::Fr,
    };
    let alt_url = queries::published_exists(&state.pool, kind, &slug, other.as_str())
        .await?
        .then(|| unit_path(&other, kind, &slug));
    let view = UnitView {
        date: nice_date(&u.published_at, &lang),
        iso: u.published_at.to_string(),
        title: u.title,
        tags: u.tags,
        body: u.rendered_html,
    };
    Ok(Html(
        UnitPage {
            ui: Ui::new(lang, &state),
            t: Texts::for_lang(&lang),
            u: view,
            alt_url,
            alt_code: other.as_str(),
        }
        .render()?,
    )
    .into_response())
}

pub async fn blog_unit(
    State(s): State<AppState>,
    Path(slug): Path<String>,
    l: PathLang,
) -> Result<Response, ServerError> {
    unit_page_inner(s, "blog", slug, l).await
}

pub async fn feed_named_post(
    State(s): State<AppState>,
    l: PathLang,
) -> Result<Response, ServerError> {
    unit_page_inner(s, "blog", FEED_SLUG.into(), l).await
}

pub async fn docs_unit(
    State(s): State<AppState>,
    Path(slug): Path<String>,
    l: PathLang,
) -> Result<Response, ServerError> {
    unit_page_inner(s, "docs", slug, l).await
}

/// Owner decision 2026-08-21: / redirects by Accept-Language, default fr.
/// 302 (not 307/301): the negotiation result may change with the client.
/// `Vary: Accept-Language` keeps caches from serving one language's redirect
/// to everyone. axum 0.8 exposes no public 302 Redirect constructor
/// (`temporary` is 307, `to` is 303), so the status + headers are emitted
/// directly.
pub async fn root(headers: axum::http::HeaderMap) -> Response {
    let lang = negotiate_lang(
        headers
            .get(header::ACCEPT_LANGUAGE)
            .and_then(|v| v.to_str().ok()),
    );
    let target = format!("{}/", crate::lang::prefix(&lang));
    (
        StatusCode::FOUND,
        [
            (
                header::LOCATION,
                HeaderValue::from_str(&target).expect("ascii path"),
            ),
            (header::VARY, HeaderValue::from_static("Accept-Language")),
        ],
    )
        .into_response()
}

#[derive(serde::Deserialize, Default)]
pub struct SearchQuery {
    pub q: Option<String>,
}

pub struct HitView {
    pub path: String,
    pub title: String,
    pub date: String,
    pub iso: String,
}

#[derive(Template)]
#[template(path = "search.html")]
pub struct SearchPage {
    ui: Ui,
    t: Texts,
    q: String,
    hits: Vec<HitView>,
}

pub async fn search_page(
    State(state): State<AppState>,
    Query(q): Query<SearchQuery>,
    lang: PathLang,
) -> Result<Response, ServerError> {
    let q_raw = q.q.unwrap_or_default().trim().to_string();
    let hits = if q_raw.is_empty() {
        Vec::new()
    } else {
        queries::search(&state.pool, &q_raw, Some(lang.as_str())).await?
    };
    let hits = hits
        .into_iter()
        .map(|h| HitView {
            path: unit_path(&lang, &h.kind, &h.slug),
            title: h.title,
            date: nice_date(&h.published_at, &lang),
            iso: h.published_at.to_string(),
        })
        .collect();
    Ok(Html(
        SearchPage {
            ui: Ui::new(lang, &state),
            t: Texts::for_lang(&lang),
            q: q_raw,
            hits,
        }
        .render()?,
    )
    .into_response())
}

pub struct FeedItemView {
    pub path: String,
    pub title: String,
    pub published_rfc3339: String,
    pub updated_rfc3339: String,
}

/// Atom 1.0 feed for one language's blog (spec §4). Standalone XML — it
/// deliberately does NOT extend base.html. askama maps the `.xml` extension
/// to its Html escaper, which escapes all five XML metacharacters as
/// numeric character refs (`&` → `&#38;`, …), so titles and slugs (user
/// content) are safe in both text nodes and attributes.
#[derive(Template)]
#[template(path = "feed.xml")]
pub struct FeedPage {
    lang_code: String,
    prefix: String,
    public_origin: String,
    t_feed_title: String,
    feed_updated: String,
    entries: Vec<FeedItemView>,
}

/// `feed_updated` is the newest entry `updated_at` (Utc::now when the feed
/// is empty): the feed's <updated> reflects actual content changes.
pub async fn feed(State(state): State<AppState>, lang: PathLang) -> Result<Response, ServerError> {
    let entries_raw = queries::recent_for_feed(&state.pool, lang.as_str(), 20).await?;
    let feed_updated = entries_raw
        .iter()
        .map(|e| e.updated_at)
        .max()
        .unwrap_or_else(chrono::Utc::now)
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let entries = entries_raw
        .into_iter()
        .map(|e| FeedItemView {
            path: unit_path(&lang, "blog", &e.slug),
            title: e.title,
            published_rfc3339: e
                .published_at
                .and_time(chrono::NaiveTime::MIN)
                .and_utc()
                .to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            updated_rfc3339: e
                .updated_at
                .to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        })
        .collect();
    let body = FeedPage {
        lang_code: lang.as_str().to_string(),
        prefix: crate::lang::prefix(&lang).to_string(),
        public_origin: state.public_origin.clone(),
        t_feed_title: match lang {
            Lang::Fr => "Blog".into(),
            Lang::En => "Blog".into(),
        },
        feed_updated,
        entries,
    }
    .render()?;
    Ok((
        [(header::CONTENT_TYPE, "application/atom+xml; charset=utf-8")],
        axum::body::Body::from(body),
    )
        .into_response())
}

#[derive(Template)]
#[template(path = "404.html")]
pub struct NotFoundPage {
    ui: Ui,
    t: Texts,
}

pub fn not_found(state: &AppState, lang: Lang) -> Response {
    (
        StatusCode::NOT_FOUND,
        Html(
            NotFoundPage {
                ui: Ui::new(lang, state),
                t: Texts::for_lang(&lang),
            }
            .render()
            .unwrap_or_else(|_| "404".into()),
        ),
    )
        .into_response()
}

/// Global fallback: parse the language from the URI prefix, default fr.
pub async fn fallback_404(State(state): State<AppState>, req: axum::extract::Request) -> Response {
    let path = req.uri().path().to_string();
    let lang = if path.starts_with("/en") {
        Lang::En
    } else {
        Lang::Fr
    };
    not_found(&state, lang)
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn extract_q(uri: &str) -> Option<String> {
        use axum::extract::{FromRequestParts, Query};
        let req = axum::http::Request::builder().uri(uri).body(()).unwrap();
        let (mut parts, ()) = req.into_parts();
        let q: Query<SearchQuery> = Query::from_request_parts(&mut parts, &()).await.unwrap();
        q.0.q
    }

    #[tokio::test]
    async fn search_query_extracts_q_and_defaults_to_none() {
        assert_eq!(
            extract_q("/fr/search?q=vaches").await.as_deref(),
            Some("vaches")
        );
        // `?q=` yields Some("") (serde_urlencoded keeps empty values); the
        // handler's trim+is_empty treats it exactly like a missing q.
        assert_eq!(extract_q("/fr/search?q=").await, Some(String::new()));
        assert_eq!(extract_q("/fr/search").await, None, "missing q stays None");
    }

    fn test_ui(lang: Lang) -> Ui {
        let other = match lang {
            Lang::Fr => Lang::En,
            Lang::En => Lang::Fr,
        };
        Ui {
            lang,
            prefix: crate::lang::prefix(&lang),
            lang_code: lang.as_str(),
            alt_prefix: crate::lang::prefix(&other),
            alt_lang_code: other.as_str(),
            asset_base: String::new(), // same-origin: "" per AppState::from_config
            entry_js: "main.js".into(),
            entry_css: "main.css".into(),
            public_origin: "https://phosmachina.example".into(),
        }
    }

    #[test]
    fn home_explains_an_empty_blog_in_the_selected_language() {
        for (lang, message) in [
            (Lang::Fr, "Aucun billet publié en français pour le moment."),
            (Lang::En, "No posts in English yet."),
        ] {
            let html = HomePage {
                ui: test_ui(lang),
                t: Texts::for_lang(&lang),
                posts: Vec::new(),
            }
            .render()
            .unwrap();
            assert!(html.contains(message), "missing empty state: {html}");
            assert!(!html.contains("<ul>"));
        }
    }

    /// Docker-free render snapshot (spec §12): fixed data, no DB. The
    /// DB-backed /fr/search?q=vaches behaviour is covered by the #[ignore]d
    /// route test in app.rs.
    #[test]
    fn search_page_renders_form_and_hits() {
        let ui = test_ui(Lang::Fr);
        let hits = vec![HitView {
            path: "/fr/blog/fr-post".into(),
            title: "Les vaches courent".into(),
            date: "1 août 2026".into(),
            iso: "2026-08-01".into(),
        }];
        let html = SearchPage {
            ui,
            t: Texts::for_lang(&Lang::Fr),
            q: "vaches".into(),
            hits,
        }
        .render()
        .unwrap();
        insta::assert_snapshot!(html);
    }

    /// Docker-free render check (spec §12 style): fixed data, no DB. The
    /// DB-backed /fr/blog/feed.xml behaviour is covered by the #[ignore]d
    /// route test in app.rs. askama 0.14 maps the .xml extension to its Html
    /// escaper, which emits numeric character refs — all five XML
    /// metacharacters (& < > ' ") must be escaped, in text nodes as well as
    /// attributes (titles and slugs are user content).
    #[test]
    fn feed_page_renders_atom_with_escaped_titles() {
        let xml = FeedPage {
            lang_code: "fr".into(),
            prefix: "/fr".into(),
            public_origin: "https://phosmachina.example".into(),
            t_feed_title: "Blog".into(),
            feed_updated: "2026-08-21T12:00:00Z".into(),
            entries: vec![FeedItemView {
                path: "/fr/blog/amp".into(),
                title: "A&<>'\"B".into(),
                published_rfc3339: "2026-08-01T00:00:00Z".into(),
                updated_rfc3339: "2026-08-02T03:04:05Z".into(),
            }],
        }
        .render()
        .unwrap();
        assert!(xml.starts_with("<?xml"));
        assert!(xml.contains("<feed xmlns=\"http://www.w3.org/2005/Atom\" xml:lang=\"fr\">"));
        assert!(xml.contains("<title>Phosmachina — Blog</title>"));
        assert!(xml.contains("href=\"https://phosmachina.example/fr/blog/feed.xml\""));
        assert!(xml.contains("<id>https://phosmachina.example/fr/blog/amp</id>"));
        assert!(xml.contains("<published>2026-08-01T00:00:00Z</published>"));
        assert!(xml.contains("<updated>2026-08-02T03:04:05Z</updated>"));
        assert_eq!(xml.matches("<entry>").count(), 1);
        assert!(xml.contains("<title>A&#38;&#60;&#62;&#39;&#34;B</title>"));
        assert!(!xml.contains("A&<"), "raw metacharacters must not leak");
    }
}
