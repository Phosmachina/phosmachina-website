mod app;
mod ingest_loop;
mod lang;
mod pages;
mod state;
mod static_files;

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

    let (migrate_only, ingest_only) = parse_flags(std::env::args().skip(1));
    let cfg = Config::from_env()?;

    let pool = sqlx::PgPool::connect(&cfg.database_url).await?;
    app::migrate(&pool).await?;
    if migrate_only {
        tracing::info!("migrations applied, exiting (--migrate-only)");
        return Ok(());
    }
    if ingest_only {
        let renderer = phos_content::kroki::KrokiRenderer::new(cfg.kroki_url.clone());
        let report = phos_content::reconcile::reconcile(
            &pool,
            &cfg.content_dir,
            &renderer,
            cfg.asset_base(),
        )
        .await?;
        println!(
            "ingest: {} scanned, {} upserted, {} unchanged, {} swept, {} diagrams, {} failed",
            report.scanned,
            report.upserted,
            report.unchanged,
            report.swept,
            report.diagrams_rendered,
            report.failed.len()
        );
        for (path, err) in &report.failed {
            println!("  failed: {path}: {err}");
        }
        return Ok(());
    }

    // Spec §11 startup: migrate → scan → serve. Boot failure logs loudly but
    // does not take the site down; the watcher starts only if the dir exists.
    {
        let report = ingest_loop::run_pass(
            cfg.database_url.clone(),
            cfg.content_dir.clone(),
            cfg.kroki_url.clone(),
            cfg.asset_base().to_string(),
        )
        .await;
        match report {
            Ok(r) => tracing::info!(
                "boot reconcile: {} scanned, {} upserted, {} unchanged, {} failed",
                r.scanned,
                r.upserted,
                r.unchanged,
                r.failed.len()
            ),
            Err(e) => {
                tracing::error!("boot reconcile failed (serving anyway, watcher disabled): {e:#}")
            }
        }
    }
    if cfg.content_dir.is_dir() {
        ingest_loop::spawn_ingest(cfg.clone());
    } else {
        tracing::error!(
            "content dir {} missing — watcher disabled",
            cfg.content_dir.display()
        );
    }

    let app = app::host_router(AppState::from_config(pool, &cfg));
    let listener = tokio::net::TcpListener::bind(cfg.bind).await?;
    tracing::info!("phos-web listening on http://{}", cfg.bind);
    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    Ok(())
}

fn parse_flags(args: impl Iterator<Item = String>) -> (bool, bool) {
    let mut migrate_only = false;
    let mut ingest_only = false;
    for a in args {
        match a.as_str() {
            "--migrate-only" => migrate_only = true,
            "--ingest-only" => ingest_only = true,
            _ => {}
        }
    }
    (migrate_only, ingest_only)
}

#[cfg(test)]
mod tests {
    #[test]
    fn flags_default_false() {
        assert_eq!(super::parse_flags(std::iter::empty()), (false, false));
    }

    #[test]
    fn flags_parse_both() {
        let args = [
            "x".to_string(),
            "--ingest-only".to_string(),
            "--migrate-only".to_string(),
        ];
        assert_eq!(super::parse_flags(args.into_iter()), (true, true));
    }
}
