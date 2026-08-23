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
    if migrate_only && ingest_only {
        tracing::warn!("--migrate-only and --ingest-only both given — running migrations only");
    }
    let cfg = Config::from_env()?;

    let pool = sqlx::PgPool::connect(&cfg.database_url).await?;
    app::migrate(&pool).await?;
    if migrate_only {
        tracing::info!("migrations applied, exiting (--migrate-only)");
        return Ok(());
    }
    if ingest_only {
        let renderer = phos_content::kroki::KrokiRenderer::new(cfg.kroki_url.clone());
        let media = phos_content::media::BunMediaGen {
            bun: cfg.media_gen_bun.clone(),
            tool: cfg.media_gen_tool.clone(),
            timeout: std::time::Duration::from_secs(cfg.media_gen_timeout_secs),
        };
        let report = phos_content::reconcile::reconcile(
            &pool,
            &cfg.content_dir,
            &cfg.media_dir,
            &renderer,
            &media,
            cfg.asset_base(),
        )
        .await?;
        println!(
            "ingest: {} scanned, {} upserted, {} unchanged, {} swept, {} diagrams, {} media, {} failed",
            report.scanned,
            report.upserted,
            report.unchanged,
            report.swept,
            report.diagrams_rendered,
            report.media_units,
            report.failed.len()
        );
        for (path, err) in &report.failed {
            println!("  failed: {path}: {err}");
        }
        if let Some(e) = &report.media_error {
            println!("  media degraded: {e}");
        }
        return Ok(());
    }

    // Spec §11 startup: migrate → scan → serve. Boot failure logs loudly but
    // does not take the site down; the watcher starts only if the dir exists.
    let mut boot_media_failed = false;
    {
        let report = ingest_loop::run_pass(
            cfg.database_url.clone(),
            cfg.content_dir.clone(),
            cfg.media_dir.clone(),
            cfg.kroki_url.clone(),
            cfg.media_gen_bun.clone(),
            cfg.media_gen_tool.clone(),
            cfg.media_gen_timeout_secs,
            cfg.asset_base().to_string(),
        )
        .await;
        match report {
            Ok(r) => {
                tracing::info!(
                    "boot reconcile: {} scanned, {} upserted, {} unchanged, {} failed",
                    r.scanned,
                    r.upserted,
                    r.unchanged,
                    r.failed.len()
                );
                if r.media_error.is_some() {
                    boot_media_failed = true;
                    tracing::warn!("boot media degraded — ingest loop will retry in 60s");
                }
            }
            Err(e) => {
                tracing::error!("boot reconcile failed (serving anyway, watcher disabled): {e:#}")
            }
        }
    }
    if cfg.content_dir.is_dir() {
        ingest_loop::spawn_ingest(cfg.clone(), boot_media_failed);
    } else {
        tracing::error!(
            "content dir {} missing — watcher disabled",
            cfg.content_dir.display()
        );
    }

    let mut app = app::host_router(AppState::from_config(pool, &cfg));

    // Dev-only livereload (spec §8): inject the reload client into HTML
    // responses and reload browsers when frontend/dist changes. tower-
    // livereload 0.10 ships no file watcher — it exposes a `Reloader` handle
    // and leaves watching to the caller (the crate's own axum example wires
    // `notify` the same way; notify is already a workspace dep).
    let _livereload_guard: Option<notify::RecommendedWatcher> = if cfg.dev {
        use notify::Watcher;

        let livereload = tower_livereload::LiveReloadLayer::new();
        let reloader = livereload.reloader();
        app = app.layer(livereload);

        // Compile-time anchor beats content_dir.parent() (fragile, brief §3).
        let dist = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../frontend/dist");
        std::fs::create_dir_all(&dist).ok();
        let watcher = notify::recommended_watcher({
            let reloader = reloader.clone();
            move |ev: Result<notify::Event, notify::Error>| {
                if ev.is_ok_and(|e| !e.kind.is_access()) {
                    reloader.reload();
                }
            }
        });
        match watcher {
            Ok(mut watcher) => match watcher.watch(&dist, notify::RecursiveMode::Recursive) {
                Ok(()) => {
                    // Boot marker (spec §8): written while the watcher is
                    // already armed and BEFORE the listener binds, so the
                    // first reload fires right after boot.
                    std::fs::write(dist.join(".boot"), format!("{}\n", std::process::id()))?;
                    tracing::info!("dev livereload watching {}", dist.display());
                    Some(watcher)
                }
                Err(e) => {
                    tracing::error!("livereload cannot watch {}: {e}", dist.display());
                    None
                }
            },
            Err(e) => {
                tracing::error!("livereload watcher init failed: {e}");
                None
            }
        }
    } else {
        None
    };

    let listener = tokio::net::TcpListener::bind(cfg.bind).await?;
    tracing::info!("phos-web listening on http://{}", cfg.bind);
    let server = axum::serve(listener, app);
    server
        .with_graceful_shutdown(async {
            #[cfg(unix)]
            {
                match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
                    Ok(mut term) => {
                        tokio::select! {
                            _ = tokio::signal::ctrl_c() => {}
                            _ = term.recv() => {}
                        }
                    }
                    Err(e) => {
                        tracing::warn!("SIGTERM listener failed: {e} — ctrl-c only");
                        let _ = tokio::signal::ctrl_c().await;
                    }
                }
            }
            #[cfg(not(unix))]
            {
                let _ = tokio::signal::ctrl_c().await;
            }
            // axum spawns this future at startup (it just awaits a signal),
            // so the log belongs after the await — it fires exactly when the
            // drain begins, not when the server boots.
            tracing::info!("shutdown signal received, draining connections");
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
