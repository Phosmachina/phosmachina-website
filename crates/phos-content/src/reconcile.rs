use crate::front_matter::split_front_matter;
use crate::kroki::DiagramRenderer;
use crate::markdown::{RenderCtx, render};
use crate::scan::scan;
use crate::store::{self, UnitToStore};
use std::path::Path;

#[derive(Debug, Default, PartialEq)]
pub struct ReconcileReport {
    pub scanned: usize,
    pub unchanged: usize,
    pub upserted: usize,
    pub swept: usize,
    pub diagrams_rendered: usize,
    pub failed: Vec<(String, String)>,
}

/// One reconciliation pass (spec §5.1): scan → skip unchanged (hash match and
/// no missing diagrams) → render + upsert → sweep → GC. Per-unit failures are
/// collected; only infrastructure failures abort the pass.
pub async fn reconcile(
    pool: &sqlx::PgPool,
    content_dir: &Path,
    renderer: &dyn DiagramRenderer,
    asset_base: &str,
) -> anyhow::Result<ReconcileReport> {
    if !content_dir.is_dir() {
        anyhow::bail!(
            "content dir {} does not exist — refusing to sweep the database (empty ≠ missing)",
            content_dir.display()
        );
    }
    let scanned_units = scan(content_dir)?;
    let stored = store::load_unit_hashes(pool).await?;
    let degraded = store::units_with_missing_diagrams(pool).await?;
    let known_diagrams = store::load_diagram_hashes(pool).await?;
    let mut report = ReconcileReport {
        scanned: scanned_units.len(),
        ..Default::default()
    };
    let mut live: Vec<String> = Vec::with_capacity(scanned_units.len());

    for su in &scanned_units {
        live.push(su.source_path.clone());
        let unchanged = stored.get(&su.source_path) == Some(&su.unit_hash);
        if unchanged && !degraded.contains(&su.source_path) {
            report.unchanged += 1;
            continue;
        }
        match process_unit(pool, su, renderer, asset_base, &known_diagrams).await {
            Ok(diagrams) => {
                report.upserted += 1;
                report.diagrams_rendered += diagrams;
            }
            Err(e) => report.failed.push((su.source_path.clone(), e.to_string())),
        }
    }

    let swept = store::sweep(pool, &live).await?;
    report.swept = swept.units as usize;
    store::gc_diagrams(pool).await?;
    Ok(report)
}

/// Render + store one unit; returns the number of newly rendered diagrams.
async fn process_unit(
    pool: &sqlx::PgPool,
    su: &crate::scan::ScannedUnit,
    renderer: &dyn DiagramRenderer,
    asset_base: &str,
    known_diagrams: &std::collections::HashSet<String>,
) -> anyhow::Result<usize> {
    let raw = std::fs::read_to_string(su.dir.join(su.index_file()))?;
    let (fm, body) = split_front_matter(&raw).map_err(|e| anyhow::anyhow!("{e}"))?;
    // Bilingual layout: the filename lang backs up an absent front-matter
    // lang (they were checked to agree at scan time). A plain index.md has
    // no fallback and must declare its lang (D18).
    let lang = fm
        .lang
        .or(su.lang)
        .ok_or_else(|| anyhow::anyhow!("`lang` missing from front-matter of {}", su.source_path))?;
    // Task 4 populates this from the media-gen report; empty for now, so
    // rendering keeps the plain /c/ <img> behavior.
    let images: std::collections::HashMap<String, crate::markdown::ImageVariants> =
        std::collections::HashMap::new();
    let ctx = RenderCtx {
        asset_base,
        kind: su.kind.as_str(),
        slug: &su.slug,
        renderer,
        known_hashes: known_diagrams.clone(),
        images: &images,
    };
    let rendered = render(&body, &ctx);
    for w in &rendered.warnings {
        tracing::warn!(unit = %su.source_path, "{w}");
    }
    let rec = UnitToStore {
        source_path: &su.source_path,
        kind: su.kind.as_str(),
        slug: &su.slug,
        lang: lang.as_str(),
        title: &fm.title,
        published_at: fm.date,
        tags: &fm.tags,
        draft: fm.draft,
        content_hash: &su.unit_hash,
        rendered_html: &rendered.html,
        body_source: &body,
        diagram_hashes: &rendered.attempted_hashes,
        images: &[],
    };
    store::upsert_unit(pool, &rec, &rendered.svg_pairs()).await?;
    Ok(rendered.diagrams.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kroki::test_helpers::FnRenderer;
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tempfile::TempDir;

    async fn pool() -> sqlx::PgPool {
        let url = std::env::var("DATABASE_URL").expect("run via `just test-integration`");
        let pool = sqlx::PgPool::connect(&url).await.unwrap();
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
        pool
    }

    fn write_unit(root: &TempDir, slug: &str, lang: &str, mermaid: bool) {
        let dir = root.path().join("blog").join(slug);
        fs::create_dir_all(&dir).unwrap();
        let diagram = if mermaid {
            "\n```mermaid\ngraph TD\n  A --> B\n```\n"
        } else {
            ""
        };
        fs::write(
            dir.join("index.md"),
            format!("+++\ntitle = \"Post {slug}\"\nlang = \"{lang}\"\ndate = 2026-08-17\n+++\n\n# {slug}\n{diagram}\n"),
        ).unwrap();
    }

    /// Bilingual slug dir (owner decision 2026-08-21): the fr file omits
    /// `lang` (filename governs), the en file repeats it agreeingly.
    fn write_bilingual_unit(root: &TempDir, slug: &str) {
        let dir = root.path().join("blog").join(slug);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("index.fr.md"),
            format!("+++\ntitle = \"Billet {slug}\"\ndate = 2026-08-17\n+++\n\n# {slug} fr\n"),
        )
        .unwrap();
        fs::write(
            dir.join("index.en.md"),
            format!("+++\ntitle = \"Post {slug}\"\nlang = \"en\"\ndate = 2026-08-17\n+++\n\n# {slug} en\n"),
        )
        .unwrap();
    }

    async fn count(pool: &sqlx::PgPool, what: &str) -> i64 {
        let sql = match what {
            "units" => "SELECT COUNT(*) FROM units",
            "diagrams" => "SELECT COUNT(*) FROM diagrams",
            _ => panic!(),
        };
        let (n,) = sqlx::query_as(sql).fetch_one(pool).await.unwrap();
        n
    }

    #[tokio::test]
    async fn missing_content_dir_is_an_error_not_a_wipe() {
        let pool =
            sqlx::PgPool::connect_lazy("postgres://phos:password@localhost:5432/nope").unwrap();
        let missing = std::path::Path::new("/definitely/not/a/content/dir");
        let err = reconcile(
            &pool,
            missing,
            &crate::kroki::test_helpers::StubRenderer,
            "",
        )
        .await
        .unwrap_err();
        // Bail-unique fragment: with Postgres up, a REMOVED guard would yield
        // `database "nope" does not exist`, which also contains "does not
        // exist" — the assertion must discriminate in the everyday dev state.
        assert!(
            err.to_string().contains("refusing to sweep"),
            "got: {err:#}"
        );
    }

    #[tokio::test]
    #[ignore = "requires `just dev-infra && just db-reset`"]
    async fn happy_path_ingests_units_and_diagrams() {
        let pool = pool().await;
        let root = TempDir::new().unwrap();
        write_unit(&root, "alpha", "fr", false);
        write_unit(&root, "beta", "en", true);
        let report = reconcile(
            &pool,
            root.path(),
            &crate::kroki::test_helpers::StubRenderer,
            "",
        )
        .await
        .unwrap();
        assert_eq!(
            report,
            ReconcileReport {
                scanned: 2,
                unchanged: 0,
                upserted: 2,
                swept: 0,
                diagrams_rendered: 1,
                failed: vec![]
            }
        );
        assert_eq!(count(&pool, "units").await, 2);
        assert_eq!(count(&pool, "diagrams").await, 1);
    }

    #[tokio::test]
    #[ignore = "requires `just dev-infra && just db-reset`"]
    async fn bilingual_slug_dir_ingests_both_langs() {
        let pool = pool().await;
        let root = TempDir::new().unwrap();
        write_bilingual_unit(&root, "hello");
        let report = reconcile(
            &pool,
            root.path(),
            &crate::kroki::test_helpers::StubRenderer,
            "",
        )
        .await
        .unwrap();
        assert_eq!(report.upserted, 2);
        assert!(report.failed.is_empty(), "{:?}", report.failed);
        // the exact predicate the unit-page alt-link/hreflang renders on
        assert!(
            crate::queries::published_exists(&pool, "blog", "hello", "en")
                .await
                .unwrap()
        );
        assert!(
            crate::queries::published_exists(&pool, "blog", "hello", "fr")
                .await
                .unwrap()
        );
        let langs: Vec<String> = sqlx::query_as(
            "SELECT lang FROM units WHERE kind = 'blog' AND slug = 'hello' ORDER BY lang",
        )
        .fetch_all(&pool)
        .await
        .unwrap()
        .into_iter()
        .map(|(lang,)| lang)
        .collect();
        assert_eq!(langs, ["en", "fr"], "two units, langs from filenames");
    }

    #[tokio::test]
    #[ignore = "requires `just dev-infra && just db-reset`"]
    async fn second_run_is_unchanged_and_skips_renderer() {
        let pool = pool().await;
        let root = TempDir::new().unwrap();
        write_unit(&root, "alpha", "fr", true);
        let calls = AtomicUsize::new(0);
        let counting = FnRenderer(|src| {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(format!("<svg>{src}</svg>"))
        });
        reconcile(&pool, root.path(), &counting, "").await.unwrap();
        let after_first = calls.load(Ordering::SeqCst);
        let report = reconcile(&pool, root.path(), &counting, "").await.unwrap();
        assert_eq!(after_first, 1);
        assert_eq!(report.unchanged, 1);
        assert_eq!(report.upserted, 0);
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "unchanged unit must not re-render"
        );
    }

    #[tokio::test]
    #[ignore = "requires `just dev-infra && just db-reset`"]
    async fn degraded_diagram_is_retried_next_scan() {
        let pool = pool().await;
        let root = TempDir::new().unwrap();
        write_unit(&root, "alpha", "fr", true);
        let failing = FnRenderer(|_| Err(crate::kroki::DiagramError::Transport("down".into())));
        let r1 = reconcile(&pool, root.path(), &failing, "").await.unwrap();
        assert_eq!(r1.diagrams_rendered, 0);
        let html: (String,) = sqlx::query_as("SELECT rendered_html FROM units")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert!(html.0.contains("<pre>"), "degraded: {}", html.0);
        // renderer recovers — retry must trigger via missing-diagram detection
        let ok = FnRenderer(|_| Ok("<svg>fixed</svg>".into()));
        let r2 = reconcile(&pool, root.path(), &ok, "").await.unwrap();
        assert_eq!(
            r2.upserted, 1,
            "degraded unit must be reprocessed despite matching hash"
        );
        assert_eq!(r2.diagrams_rendered, 1);
        assert_eq!(count(&pool, "diagrams").await, 1);
    }

    #[tokio::test]
    #[ignore = "requires `just dev-infra && just db-reset`"]
    async fn sweep_removes_deleted_units_and_gcs_diagrams() {
        let pool = pool().await;
        let root = TempDir::new().unwrap();
        write_unit(&root, "alpha", "fr", true);
        write_unit(&root, "beta", "fr", false);
        reconcile(
            &pool,
            root.path(),
            &crate::kroki::test_helpers::StubRenderer,
            "",
        )
        .await
        .unwrap();
        fs::remove_dir_all(root.path().join("blog").join("alpha")).unwrap();
        let report = reconcile(
            &pool,
            root.path(),
            &crate::kroki::test_helpers::StubRenderer,
            "",
        )
        .await
        .unwrap();
        assert_eq!(report.swept, 1);
        assert_eq!(count(&pool, "units").await, 1);
        assert_eq!(count(&pool, "diagrams").await, 0, "orphan diagram GC'd");
    }

    #[tokio::test]
    #[ignore = "requires `just dev-infra && just db-reset`"]
    async fn bad_file_is_reported_and_does_not_block_others() {
        let pool = pool().await;
        let root = TempDir::new().unwrap();
        write_unit(&root, "good", "fr", false);
        let bad_dir = root.path().join("blog").join("bad");
        fs::create_dir_all(&bad_dir).unwrap();
        fs::write(bad_dir.join("index.md"), "no front-matter here\n").unwrap();
        let report = reconcile(
            &pool,
            root.path(),
            &crate::kroki::test_helpers::StubRenderer,
            "",
        )
        .await
        .unwrap();
        assert_eq!(report.upserted, 1);
        assert_eq!(report.failed.len(), 1);
        assert_eq!(report.failed[0].0, "blog/bad/index.md");
        assert_eq!(count(&pool, "units").await, 1);
    }
}
