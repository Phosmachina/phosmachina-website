mod app;
mod state;

use phos_core::config::Config;
use state::AppState;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "phos_web=info,tower_http=info".into()),
        )
        .init();

    let migrate_only = std::env::args().any(|a| a == "--migrate-only");
    let cfg = Config::from_env()?;

    let pool = sqlx::PgPool::connect(&cfg.database_url).await?;
    app::migrate(&pool).await?;
    if migrate_only {
        tracing::info!("migrations applied, exiting (--migrate-only)");
        return Ok(());
    }

    let app = app::build_router(AppState::new(pool, !cfg.dev));
    let listener = tokio::net::TcpListener::bind(cfg.bind).await?;
    tracing::info!("phos-web listening on http://{}", cfg.bind);
    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    Ok(())
}
