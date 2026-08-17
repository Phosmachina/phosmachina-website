#[derive(Clone)]
pub struct AppState {
    pub pool: sqlx::PgPool,
    /// Minify HTML responses (spec decision 16): true when not in dev mode.
    pub minify: bool,
}

impl AppState {
    pub fn new(pool: sqlx::PgPool, minify: bool) -> Self {
        Self { pool, minify }
    }
}
