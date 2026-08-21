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
    /// Content directory — served by the static file router (`/c`).
    pub content_dir: std::path::PathBuf,
}

impl AppState {
    pub fn from_config(pool: sqlx::PgPool, cfg: &phos_core::config::Config) -> Self {
        Self {
            pool,
            minify: !cfg.dev,
            asset_base: cfg.asset_base().to_string(),
            public_origin: cfg.public_origin.clone(),
            static_origin: cfg.static_origin.clone(),
            content_dir: cfg.content_dir.clone(),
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
}
