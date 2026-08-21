/// Request-shared state: DB pool plus config-derived serving parameters.
#[derive(Clone)]
pub struct AppState {
    pub pool: sqlx::PgPool,
    /// Minify HTML responses (spec decision 16): true when not in dev mode.
    pub minify: bool,
    /// Prefix for asset URLs ("" for same-origin, STATIC_ORIGIN otherwise).
    pub asset_base: String,
    /// Absolute origin used for canonical/feed URLs (PUBLIC_ORIGIN).
    pub public_origin: String,
    /// Static origin (STATIC_ORIGIN, spec §5.4): drives Host-based dispatch
    /// to the static-only router.
    pub static_origin: Option<String>,
    /// Entry asset filenames (`(js, css)`, B3): hashed names from the
    /// embedded bundle in production, plain fallback in dev/fresh clones.
    pub entry: (String, String),
    /// Content directory — served by the static file router (`/c`).
    pub content_dir: std::path::PathBuf,
    /// Media root — hash-addressed variant files served by `/m`.
    pub media_dir: std::path::PathBuf,
}

impl AppState {
    pub fn from_config(pool: sqlx::PgPool, cfg: &phos_core::config::Config) -> Self {
        Self {
            pool,
            minify: !cfg.dev,
            asset_base: cfg.asset_base().to_string(),
            public_origin: cfg.public_origin.clone(),
            static_origin: cfg.static_origin.clone(),
            entry: crate::static_files::resolve_entries(),
            content_dir: cfg.content_dir.clone(),
            media_dir: cfg.media_dir.clone(),
        }
    }

    /// Test/constructor convenience: point the state at a specific content
    /// directory (struct update one-liner).
    pub fn with_content_dir(self, dir: std::path::PathBuf) -> Self {
        Self {
            content_dir: dir,
            ..self
        }
    }

    /// Test/constructor convenience (mirrors with_content_dir).
    pub fn with_media_dir(self, dir: std::path::PathBuf) -> Self {
        Self {
            media_dir: dir,
            ..self
        }
    }
}
