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
    /// Content directory — served by the static file router (Task 6).
    #[allow(dead_code)] // consumed by Task 6/7 (media + content serving)
    pub content_dir: std::path::PathBuf,
}

impl AppState {
    pub fn from_config(pool: sqlx::PgPool, cfg: &phos_core::config::Config) -> Self {
        Self {
            pool,
            minify: !cfg.dev,
            asset_base: cfg.asset_base().to_string(),
            public_origin: cfg.public_origin.clone(),
            content_dir: cfg.content_dir.clone(),
        }
    }
}
