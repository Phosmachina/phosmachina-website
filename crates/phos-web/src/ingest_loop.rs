use phos_content::reconcile::ReconcileReport;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

const QUIET: Duration = Duration::from_millis(500);
/// Delayed self-retry for degraded media (decision 20, plan D): a failed
/// media pass re-arms itself without needing a watcher event.
const MEDIA_RETRY: Duration = Duration::from_secs(60);

/// One reconcile pass, offloaded to the blocking pool and serialized by the
/// caller's mutex (B2 final-review notes: reconcile mixes std::fs + ureq).
/// Owns a dedicated pool: sqlx connections bind to their creating runtime,
/// so the server's pool must not cross into this nested one.
pub async fn run_pass(
    database_url: String,
    content_dir: PathBuf,
    media_root: PathBuf,
    kroki_url: String,
    media_bun: String,
    media_tool: String,
    media_timeout_secs: u64,
    asset_base: String,
) -> anyhow::Result<ReconcileReport> {
    tokio::task::spawn_blocking(move || {
        let renderer = phos_content::kroki::KrokiRenderer::new(kroki_url);
        let media = phos_content::media::BunMediaGen {
            bun: media_bun,
            tool: media_tool,
            timeout: Duration::from_secs(media_timeout_secs),
        };
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(async {
                let pool = sqlx::PgPool::connect(&database_url).await?;
                phos_content::reconcile::reconcile(
                    &pool,
                    &content_dir,
                    &media_root,
                    &renderer,
                    &media,
                    &asset_base,
                )
                .await
            })
    })
    .await?
}

/// Returns once no new event arrived for `quiet` (debounce by quiet period).
pub async fn debounce_wait(quiet: Duration, rx: &mut tokio::sync::mpsc::Receiver<()>) {
    loop {
        let sleep = tokio::time::sleep(quiet);
        tokio::pin!(sleep);
        tokio::select! {
            _ = &mut sleep => return,
            another = rx.recv() => {
                if another.is_none() {
                    // Channel closed: the close rides along with (or right
                    // after) the final event, so the quiet period must still
                    // be honored — otherwise a burst's last event is never
                    // debounced (the brief's own timing test demands 700ms).
                    tokio::time::sleep(quiet).await;
                    return;
                }
            }
        }
    }
}

fn schedule_retry(pending: &Arc<AtomicBool>, tx: &tokio::sync::mpsc::Sender<()>, delay: Duration) {
    let tx = tx.clone();
    let pending = Arc::clone(pending);
    tokio::spawn(async move {
        tokio::time::sleep(delay).await;
        // Clear BEFORE the ping so the pass the ping triggers can re-arm on failure.
        pending.store(false, Ordering::SeqCst);
        let _ = tx.try_send(());
    });
}

/// Boot pass + watcher + SIGHUP. The mutex serializes every trigger.
pub fn spawn_ingest(cfg: phos_core::config::Config, boot_media_failed: bool) {
    use notify::Watcher;
    let (tx, mut rx) = tokio::sync::mpsc::channel::<()>(64);
    let guard = std::sync::Arc::new(tokio::sync::Mutex::new(()));

    // SIGHUP → same channel. Registered BEFORE the watcher init: both watcher
    // failure paths early-return, and SIGHUP's default disposition terminates
    // the process — the documented re-ingest trigger must not become a kill
    // switch just because watching failed.
    #[cfg(unix)]
    {
        let tx = tx.clone();
        tokio::spawn(async move {
            match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup()) {
                Ok(mut sig) => {
                    while sig.recv().await.is_some() {
                        let _ = tx.try_send(());
                    }
                }
                Err(e) => tracing::warn!("SIGHUP listener registration failed: {e}"),
            }
        });
    }

    // notify watcher → coalesced pings. Failure logs and disables watching
    // (the server keeps serving; boot reconcile already ran or failed loudly).
    let mut watcher = match notify::recommended_watcher({
        let tx = tx.clone();
        move |ev: Result<notify::Event, notify::Error>| {
            if ev.is_ok() {
                let _ = tx.try_send(());
            }
        }
    }) {
        Ok(w) => w,
        Err(e) => {
            tracing::error!("watcher init failed: {e} — live reload disabled");
            return;
        }
    };
    if let Err(e) = watcher.watch(&cfg.content_dir, notify::RecursiveMode::Recursive) {
        tracing::error!(
            "watcher cannot watch {}: {e} — live reload disabled",
            cfg.content_dir.display()
        );
        return;
    }

    let database_url = cfg.database_url.clone();
    let dir = cfg.content_dir.clone();
    let media_root = cfg.media_dir.clone();
    let kroki = cfg.kroki_url.clone();
    let media_bun = cfg.media_gen_bun.clone();
    let media_tool = cfg.media_gen_tool.clone();
    let media_timeout = cfg.media_gen_timeout_secs;
    let asset_base = cfg.asset_base().to_string();
    let retry_tx = tx.clone();
    tokio::spawn(async move {
        let _watcher = watcher; // the task owns the watcher: stays alive, no mem::forget
        // Invariant: retry_pending is true iff a retry timer is counting
        // down. Only the timer task clears it (right before its ping), so
        // the pass a retry triggers can re-arm on failure — self-heal
        // survives outages longer than one retry.
        let retry_pending = Arc::new(AtomicBool::new(boot_media_failed));
        if boot_media_failed {
            schedule_retry(&retry_pending, &retry_tx, MEDIA_RETRY);
        }
        while rx.recv().await.is_some() {
            debounce_wait(QUIET, &mut rx).await;
            let _guard = guard.clone().lock_owned().await;
            match run_pass(
                database_url.clone(),
                dir.clone(),
                media_root.clone(),
                kroki.clone(),
                media_bun.clone(),
                media_tool.clone(),
                media_timeout,
                asset_base.clone(),
            )
            .await
            {
                Ok(r) => {
                    tracing::info!(
                        "reconcile: {} scanned, {} upserted, {} unchanged, {} swept, {} diagrams, {} media, {} failed",
                        r.scanned,
                        r.upserted,
                        r.unchanged,
                        r.swept,
                        r.diagrams_rendered,
                        r.media_units,
                        r.failed.len()
                    );
                    if r.media_error.is_some() {
                        if !retry_pending.swap(true, Ordering::SeqCst) {
                            tracing::info!("media degraded — retry scheduled in 60s");
                            schedule_retry(&retry_pending, &retry_tx, MEDIA_RETRY);
                        }
                    }
                }
                Err(e) => tracing::error!("reconcile pass failed: {e:#}"),
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test(start_paused = true)]
    async fn debounce_returns_after_quiet_period() {
        let (tx, mut rx) = tokio::sync::mpsc::channel::<()>(16);
        tx.send(()).await.unwrap();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(200)).await;
            let _ = tx.try_send(()); // burst: second event inside the quiet window
        });
        let started = tokio::time::Instant::now();
        debounce_wait(Duration::from_millis(500), &mut rx).await;
        assert!(
            started.elapsed() >= Duration::from_millis(700),
            "timer restarts on each event: 200 + 500 = 700ms minimum"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn schedule_retry_fires_after_delay() {
        let (tx, mut rx) = tokio::sync::mpsc::channel::<()>(4);
        let pending = Arc::new(AtomicBool::new(true));
        super::schedule_retry(&pending, &tx, Duration::from_millis(600));
        let started = tokio::time::Instant::now();
        rx.recv().await.unwrap();
        assert!(
            started.elapsed() >= Duration::from_millis(600),
            "retry ping must not fire before the delay"
        );
        assert!(
            !pending.load(Ordering::SeqCst),
            "timer firing clears pending-ness, so the next failing pass can re-arm"
        );
    }

    #[tokio::test]
    #[ignore = "requires `just dev-infra && just db-reset`"]
    async fn run_pass_ingests_and_repeats_unchanged() {
        let url = std::env::var("DATABASE_URL").unwrap();
        let pool = sqlx::PgPool::connect(&url).await.unwrap();
        for t in [
            "DELETE FROM unit_diagrams",
            "DELETE FROM units",
            "DELETE FROM diagrams",
        ] {
            sqlx::query(t).execute(&pool).await.unwrap();
        }
        drop(pool);
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = tmp.path().join("blog/live");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("index.md"),
            "+++\ntitle = \"Live\"\nlang = \"fr\"\ndate = 2026-08-21\n+++\n\n# Live\n",
        )
        .unwrap();
        let r1 = run_pass(
            url.clone(),
            tmp.path().to_path_buf(),
            tmp.path().join("media"),
            "http://127.0.0.1:1".into(),
            "bun".into(),
            "tools/media-gen.ts".into(),
            120,
            String::new(),
        )
        .await
        .unwrap();
        assert_eq!((r1.scanned, r1.upserted), (1, 1));
        let r2 = run_pass(
            url,
            tmp.path().to_path_buf(),
            tmp.path().join("media"),
            "http://127.0.0.1:1".into(),
            "bun".into(),
            "tools/media-gen.ts".into(),
            120,
            String::new(),
        )
        .await
        .unwrap();
        assert_eq!(
            (r2.scanned, r2.unchanged, r2.upserted),
            (1, 1, 0),
            "hash cache holds"
        );
    }
}
