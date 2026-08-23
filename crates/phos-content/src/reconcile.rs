use crate::front_matter::split_front_matter;
use crate::kroki::DiagramRenderer;
use crate::markdown::{ImageVariants, RenderCtx, render};
use crate::media::{self, Manifest, MediaGen, MediaJob};
use crate::scan::scan;
use crate::store::{self, UnitToStore};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

#[derive(Debug, Default, PartialEq)]
pub struct ReconcileReport {
    pub scanned: usize,
    pub unchanged: usize,
    pub upserted: usize,
    pub swept: usize,
    pub diagrams_rendered: usize,
    pub media_units: usize,
    /// Set when the media pass degraded (spawn failure or any per-image
    /// error) — drives the ingest loop's delayed retry (decision 20, plan D).
    pub media_error: Option<String>,
    pub failed: Vec<(String, String)>,
}

/// One reconciliation pass (spec §5.1): scan → skip unchanged (hash match,
/// no missing diagrams, no degraded media) → one batched media-gen spawn →
/// render + upsert → sweep (unlinking dead variant files) → GC. Per-unit
/// failures are collected; only infrastructure failures abort the pass.
pub async fn reconcile(
    pool: &sqlx::PgPool,
    content_dir: &Path,
    media_root: &Path,
    renderer: &dyn DiagramRenderer,
    media: &dyn MediaGen,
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

    // Degraded-media retry (decision 20): a unit whose raster files are not
    // fully covered by media_images rows reprocesses despite a hash match —
    // the same contract as units_with_missing_diagrams.
    let stored_media = store::load_media_relpaths(pool).await?;
    let mut degraded_media: HashSet<String> = Default::default();
    for su in &scanned_units {
        let stored_relpaths = stored_media.get(&su.source_path);
        if media::raster_files(&su.dir)
            .iter()
            .any(|rel| !stored_relpaths.is_some_and(|s| s.contains(rel)))
        {
            degraded_media.insert(su.source_path.clone());
        }
    }

    let mut needs_work: Vec<&crate::scan::ScannedUnit> = Vec::new();
    for su in &scanned_units {
        live.push(su.source_path.clone());
        let unchanged = stored.get(&su.source_path) == Some(&su.unit_hash);
        if unchanged
            && !degraded.contains(&su.source_path)
            && !degraded_media.contains(&su.source_path)
        {
            report.unchanged += 1;
            continue;
        }
        needs_work.push(su);
    }

    // One media-gen spawn per pass, over all changed units (decision 20).
    // Jobs are deduped by (kind, slug): a bilingual slug dir is two units
    // sharing one image set.
    let mut images_by_unit: HashMap<String, HashMap<String, ImageVariants>> = HashMap::new();
    let mut store_images: HashMap<String, Vec<store::ImageToStore>> = HashMap::new();
    if !needs_work.is_empty() {
        let mut jobs: BTreeMap<(String, String), MediaJob> = BTreeMap::new();
        for su in &needs_work {
            let images = media::raster_files(&su.dir);
            if images.is_empty() {
                continue;
            }
            jobs.entry((su.kind.as_str().to_string(), su.slug.clone()))
                .or_insert(MediaJob {
                    kind: su.kind.as_str().to_string(),
                    slug: su.slug.clone(),
                    dir: su.dir.clone(),
                    images,
                });
        }
        if !jobs.is_empty() {
            let manifest = Manifest {
                media_root: media_root.to_path_buf(),
                widths: media::WIDTHS.to_vec(),
                jobs: jobs.into_values().collect(),
            };
            match media.generate(&manifest) {
                Ok(rep) => {
                    let by_key: HashMap<(String, String), &media::UnitMedia> = rep
                        .units
                        .iter()
                        .map(|u| ((u.kind.clone(), u.slug.clone()), u))
                        .collect();
                    let mut errored_images = 0usize;
                    for su in &needs_work {
                        let Some(unit_rep) =
                            by_key.get(&(su.kind.as_str().to_string(), su.slug.clone()))
                        else {
                            continue;
                        };
                        let mut render_map = HashMap::new();
                        let mut to_store = Vec::new();
                        for img in &unit_rep.images {
                            if img.error.is_some() {
                                errored_images += 1;
                                continue; // retried next pass via relpath check
                            }
                            render_map.insert(
                                img.relpath.clone(),
                                ImageVariants {
                                    hash: img.hash.clone(),
                                    variants: img
                                        .variants
                                        .iter()
                                        .map(|v| crate::markdown::VariantInfo {
                                            width: v.width.max(0) as u32,
                                            format: v.format.clone(),
                                            url: format!(
                                                "{}/m/{}",
                                                asset_base,
                                                crate::markdown::encode_url(&v.relpath)
                                            ),
                                        })
                                        .collect(),
                                },
                            );
                            to_store.push(store::ImageToStore {
                                relpath: img.relpath.clone(),
                                source_hash: img.hash.clone(),
                                variants: img
                                    .variants
                                    .iter()
                                    .map(|v| store::VariantToStore {
                                        width: v.width,
                                        format: v.format.clone(),
                                        relpath: v.relpath.clone(),
                                    })
                                    .collect(),
                            });
                        }
                        images_by_unit.insert(su.source_path.clone(), render_map);
                        store_images.insert(su.source_path.clone(), to_store);
                    }
                    if errored_images > 0 {
                        report.media_error = Some(format!(
                            "{errored_images} image(s) errored in media-gen report"
                        ));
                    }
                }
                Err(e) => {
                    tracing::error!(
                        "media-gen failed: {e} — images degrade to /c/ and retry next pass"
                    );
                    report.media_error = Some(e.to_string());
                }
            }
        }
    }

    let no_images: HashMap<String, ImageVariants> = HashMap::new();
    let no_store: Vec<store::ImageToStore> = Vec::new();
    for su in needs_work {
        let images = images_by_unit.get(&su.source_path).unwrap_or(&no_images);
        let to_store = store_images.get(&su.source_path).unwrap_or(&no_store);
        match process_unit(
            pool,
            su,
            renderer,
            asset_base,
            &known_diagrams,
            images,
            to_store,
        )
        .await
        {
            Ok((diagrams, orphans)) => {
                report.upserted += 1;
                report.diagrams_rendered += diagrams;
                if !to_store.is_empty() {
                    report.media_units += 1;
                }
                unlink_media_files(media_root, &orphans);
            }
            Err(e) => report.failed.push((su.source_path.clone(), e.to_string())),
        }
    }

    let swept = store::sweep(pool, &live).await?;
    report.swept = swept.units as usize;
    unlink_media_files(media_root, &swept.media_files);
    store::gc_diagrams(pool).await?;
    Ok(report)
}

/// Best-effort unlink of media-root-relative variant files (sweep deaths and
/// re-upsert replacements share it). NotFound is fine — races a manual wipe.
fn unlink_media_files(media_root: &Path, rels: &[String]) {
    for rel in rels {
        let file = media_root.join(rel);
        if let Err(e) = std::fs::remove_file(&file)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!("cannot remove variant file {}: {e}", file.display());
        }
    }
}

/// Render + store one unit; returns the number of newly rendered diagrams
/// plus the replaced variant relpaths (orphan files to unlink post-commit).
async fn process_unit(
    pool: &sqlx::PgPool,
    su: &crate::scan::ScannedUnit,
    renderer: &dyn DiagramRenderer,
    asset_base: &str,
    known_diagrams: &HashSet<String>,
    media_images: &HashMap<String, ImageVariants>,
    store_images: &[store::ImageToStore],
) -> anyhow::Result<(usize, Vec<String>)> {
    let raw = std::fs::read_to_string(su.dir.join(su.index_file()))?;
    let (fm, body) = split_front_matter(&raw).map_err(|e| anyhow::anyhow!("{e}"))?;
    // Bilingual layout: the filename lang backs up an absent front-matter
    // lang (they were checked to agree at scan time). A plain index.md has
    // no fallback and must declare its lang (D18).
    let lang = fm
        .lang
        .or(su.lang)
        .ok_or_else(|| anyhow::anyhow!("`lang` missing from front-matter of {}", su.source_path))?;
    let ctx = RenderCtx {
        asset_base,
        kind: su.kind.as_str(),
        slug: &su.slug,
        renderer,
        known_hashes: known_diagrams.clone(),
        images: media_images,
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
        lang_hash: &su.lang_hash,
        rendered_html: &rendered.html,
        body_source: &body,
        diagram_hashes: &rendered.attempted_hashes,
        images: store_images,
    };
    let orphans = store::upsert_unit(pool, &rec, &rendered.svg_pairs()).await?;
    Ok((rendered.diagrams.len(), orphans))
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
        sqlx::query("DELETE FROM media_variants")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM media_images")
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

    fn media_root(root: &TempDir) -> std::path::PathBuf {
        let p = root.path().join("media-root");
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    fn ok_report() -> crate::media::Report {
        // One image, 2 widths × 2 formats, hash "h1" — matches assets/pic.png
        serde_json::from_str(
            r#"{"units":[{"kind":"blog","slug":"picpost","images":[
                {"relpath":"assets/pic.png","hash":"h1","error":null,
                 "variants":[
                   {"width":480,"format":"webp","relpath":"blog/picpost/h1-480.webp"},
                   {"width":480,"format":"avif","relpath":"blog/picpost/h1-480.avif"},
                   {"width":960,"format":"webp","relpath":"blog/picpost/h1-960.webp"},
                   {"width":960,"format":"avif","relpath":"blog/picpost/h1-960.avif"}]}]}]}"#,
        )
        .unwrap()
    }

    fn ok_report2() -> crate::media::Report {
        // Replacement image set: different hash "h2", different relpaths
        serde_json::from_str(
            r#"{"units":[{"kind":"blog","slug":"picpost","images":[
                {"relpath":"assets/pic.png","hash":"h2","error":null,
                 "variants":[
                   {"width":480,"format":"webp","relpath":"blog/picpost/h2-480.webp"},
                   {"width":480,"format":"avif","relpath":"blog/picpost/h2-480.avif"}]}]}]}"#,
        )
        .unwrap()
    }

    #[tokio::test]
    async fn missing_content_dir_is_an_error_not_a_wipe() {
        let pool =
            sqlx::PgPool::connect_lazy("postgres://phos:password@localhost:5432/nope").unwrap();
        let missing = std::path::Path::new("/definitely/not/a/content/dir");
        let media_root = TempDir::new().unwrap();
        let err = reconcile(
            &pool,
            missing,
            media_root.path(),
            &crate::kroki::test_helpers::StubRenderer,
            &crate::media::test_helpers::StubMediaGen,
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
            &media_root(&root),
            &crate::kroki::test_helpers::StubRenderer,
            &crate::media::test_helpers::StubMediaGen,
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
                media_units: 0,
                media_error: None,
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
            &media_root(&root),
            &crate::kroki::test_helpers::StubRenderer,
            &crate::media::test_helpers::StubMediaGen,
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
    async fn lang_edit_bumps_only_that_languages_updated_at() {
        let pool = pool().await;
        let root = TempDir::new().unwrap();
        write_bilingual_unit(&root, "hello");
        reconcile(
            &pool,
            root.path(),
            &media_root(&root),
            &crate::kroki::test_helpers::StubRenderer,
            &crate::media::test_helpers::StubMediaGen,
            "",
        )
        .await
        .unwrap();
        let stamps: Vec<(String, String)> = sqlx::query_as(
            "SELECT lang, updated_at::text FROM units WHERE slug = 'hello' ORDER BY lang",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        // edit ONLY the fr text
        fs::write(
            root.path().join("blog/hello/index.fr.md"),
            "+++\ntitle = \"Billet hello v2\"\ndate = 2026-08-17\n+++\n\n# hello fr v2\n",
        )
        .unwrap();
        reconcile(
            &pool,
            root.path(),
            &media_root(&root),
            &crate::kroki::test_helpers::StubRenderer,
            &crate::media::test_helpers::StubMediaGen,
            "",
        )
        .await
        .unwrap();
        let after: Vec<(String, String)> = sqlx::query_as(
            "SELECT lang, updated_at::text FROM units WHERE slug = 'hello' ORDER BY lang",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        let old_fr = &stamps.iter().find(|(l, _)| l == "fr").unwrap().1;
        let old_en = &stamps.iter().find(|(l, _)| l == "en").unwrap().1;
        let new_fr = &after.iter().find(|(l, _)| l == "fr").unwrap().1;
        let new_en = &after.iter().find(|(l, _)| l == "en").unwrap().1;
        assert_ne!(old_fr, new_fr, "edited lang's feed timestamp bumped");
        assert_eq!(
            old_en, new_en,
            "untouched lang's feed timestamp preserved (D19 amended)"
        );
    }

    #[tokio::test]
    #[ignore = "requires `just dev-infra && just db-reset`"]
    async fn missing_lang_is_a_per_unit_failure_with_a_named_message() {
        let pool = pool().await;
        let root = TempDir::new().unwrap();
        let dir = root.path().join("blog/nolang");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("index.md"),
            "+++\ntitle = \"T\"\ndate = 2026-08-21\n+++\n\nno lang\n",
        )
        .unwrap();
        let report = reconcile(
            &pool,
            root.path(),
            &media_root(&root),
            &crate::kroki::test_helpers::StubRenderer,
            &crate::media::test_helpers::StubMediaGen,
            "",
        )
        .await
        .unwrap();
        assert_eq!(report.failed.len(), 1);
        assert!(
            report.failed[0]
                .1
                .contains("`lang` missing from front-matter"),
            "got: {:?}",
            report.failed[0].1
        );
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
        reconcile(
            &pool,
            root.path(),
            &media_root(&root),
            &counting,
            &crate::media::test_helpers::StubMediaGen,
            "",
        )
        .await
        .unwrap();
        let after_first = calls.load(Ordering::SeqCst);
        let report = reconcile(
            &pool,
            root.path(),
            &media_root(&root),
            &counting,
            &crate::media::test_helpers::StubMediaGen,
            "",
        )
        .await
        .unwrap();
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
        let r1 = reconcile(
            &pool,
            root.path(),
            &media_root(&root),
            &failing,
            &crate::media::test_helpers::StubMediaGen,
            "",
        )
        .await
        .unwrap();
        assert_eq!(r1.diagrams_rendered, 0);
        let html: (String,) = sqlx::query_as("SELECT rendered_html FROM units")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert!(html.0.contains("<pre>"), "degraded: {}", html.0);
        // renderer recovers — retry must trigger via missing-diagram detection
        let ok = FnRenderer(|_| Ok("<svg>fixed</svg>".into()));
        let r2 = reconcile(
            &pool,
            root.path(),
            &media_root(&root),
            &ok,
            &crate::media::test_helpers::StubMediaGen,
            "",
        )
        .await
        .unwrap();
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
            &media_root(&root),
            &crate::kroki::test_helpers::StubRenderer,
            &crate::media::test_helpers::StubMediaGen,
            "",
        )
        .await
        .unwrap();
        fs::remove_dir_all(root.path().join("blog").join("alpha")).unwrap();
        let report = reconcile(
            &pool,
            root.path(),
            &media_root(&root),
            &crate::kroki::test_helpers::StubRenderer,
            &crate::media::test_helpers::StubMediaGen,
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
            &media_root(&root),
            &crate::kroki::test_helpers::StubRenderer,
            &crate::media::test_helpers::StubMediaGen,
            "",
        )
        .await
        .unwrap();
        assert_eq!(report.upserted, 1);
        assert_eq!(report.failed.len(), 1);
        assert_eq!(report.failed[0].0, "blog/bad/index.md");
        assert_eq!(count(&pool, "units").await, 1);
    }

    #[tokio::test]
    #[ignore = "requires `just dev-infra && just db-reset`"]
    async fn media_variants_stored_and_picture_rendered() {
        let pool = pool().await;
        let root = TempDir::new().unwrap();
        let dir = root.path().join("blog/picpost");
        fs::create_dir_all(dir.join("assets")).unwrap();
        fs::write(dir.join("index.md"),
            "+++\ntitle = \"Pics\"\nlang = \"fr\"\ndate = 2026-08-21\n+++\n\n![alt](assets/pic.png)\n").unwrap();
        fs::write(dir.join("assets/pic.png"), b"png-bytes").unwrap();
        let mgen =
            crate::media::test_helpers::FnMediaGen(|_: &crate::media::Manifest| Ok(ok_report()));
        let report = reconcile(
            &pool,
            root.path(),
            &media_root(&root),
            &crate::kroki::test_helpers::StubRenderer,
            &mgen,
            "",
        )
        .await
        .unwrap();
        assert_eq!(report.media_units, 1);
        let html: (String,) = sqlx::query_as("SELECT rendered_html FROM units")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert!(html.0.contains("<picture>"), "html: {}", html.0);
        assert!(html.0.contains("/m/blog/picpost/h1-480.avif"));
        assert!(html.0.contains(r#"src="/c/blog/picpost/assets/pic.png""#));
        let (variants,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM media_variants")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(variants, 4);
    }

    #[tokio::test]
    #[ignore = "requires `just dev-infra && just db-reset`"]
    async fn media_failure_degrades_then_retries_next_pass() {
        let pool = pool().await;
        let root = TempDir::new().unwrap();
        let dir = root.path().join("blog/picpost");
        fs::create_dir_all(dir.join("assets")).unwrap();
        fs::write(dir.join("index.md"),
            "+++\ntitle = \"Pics\"\nlang = \"fr\"\ndate = 2026-08-21\n+++\n\n![alt](assets/pic.png)\n").unwrap();
        fs::write(dir.join("assets/pic.png"), b"png-bytes").unwrap();
        let failing = crate::media::test_helpers::FnMediaGen(|_: &crate::media::Manifest| {
            Err("bun missing".into())
        });
        reconcile(
            &pool,
            root.path(),
            &media_root(&root),
            &crate::kroki::test_helpers::StubRenderer,
            &failing,
            "",
        )
        .await
        .unwrap();
        let html: (String,) = sqlx::query_as("SELECT rendered_html FROM units")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert!(html.0.contains(r#"src="/c/blog/picpost/assets/pic.png""#));
        assert!(!html.0.contains("<picture>"));
        let (rows,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM media_images")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(rows, 0);
        // tool recovers — retry must trigger despite the unchanged unit hash
        let mgen =
            crate::media::test_helpers::FnMediaGen(|_: &crate::media::Manifest| Ok(ok_report()));
        let r2 = reconcile(
            &pool,
            root.path(),
            &media_root(&root),
            &crate::kroki::test_helpers::StubRenderer,
            &mgen,
            "",
        )
        .await
        .unwrap();
        assert_eq!(r2.upserted, 1, "degraded media unit must be reprocessed");
        assert_eq!(r2.media_units, 1);
    }

    #[tokio::test]
    #[ignore = "requires `just dev-infra && just db-reset`"]
    async fn media_error_is_reported_then_cleared() {
        let pool = pool().await;
        let root = TempDir::new().unwrap();
        let dir = root.path().join("blog/picpost");
        fs::create_dir_all(dir.join("assets")).unwrap();
        fs::write(dir.join("index.md"),
            "+++\ntitle = \"Pics\"\nlang = \"fr\"\ndate = 2026-08-21\n+++\n\n![alt](assets/pic.png)\n").unwrap();
        fs::write(dir.join("assets/pic.png"), b"png-bytes").unwrap();
        let failing = crate::media::test_helpers::FnMediaGen(|_: &crate::media::Manifest| {
            Err("bun missing".into())
        });
        let r1 = reconcile(
            &pool,
            root.path(),
            &media_root(&root),
            &crate::kroki::test_helpers::StubRenderer,
            &failing,
            "",
        )
        .await
        .unwrap();
        assert!(
            r1.media_error.is_some(),
            "spawn failure surfaces in the report"
        );
        let mgen =
            crate::media::test_helpers::FnMediaGen(|_: &crate::media::Manifest| Ok(ok_report()));
        let r2 = reconcile(
            &pool,
            root.path(),
            &media_root(&root),
            &crate::kroki::test_helpers::StubRenderer,
            &mgen,
            "",
        )
        .await
        .unwrap();
        assert!(r2.media_error.is_none(), "recovered pass clears it");
    }

    #[tokio::test]
    #[ignore = "requires `just dev-infra && just db-reset`"]
    async fn per_image_media_error_is_reported_and_unit_degrades() {
        let pool = pool().await;
        let root = TempDir::new().unwrap();
        let dir = root.path().join("blog/picpost");
        fs::create_dir_all(dir.join("assets")).unwrap();
        fs::write(dir.join("index.md"),
            "+++\ntitle = \"Pics\"\nlang = \"fr\"\ndate = 2026-08-21\n+++\n\n![alt](assets/pic.png)\n").unwrap();
        fs::write(dir.join("assets/pic.png"), b"png-bytes").unwrap();
        // the tool's failure shape for one image: error set, no variants
        let mgen = crate::media::test_helpers::FnMediaGen(|_: &crate::media::Manifest| {
            Ok(serde_json::from_str(
                r#"{"units":[{"kind":"blog","slug":"picpost","images":[
                    {"relpath":"assets/pic.png","hash":"","error":"decode failed",
                     "variants":[]}]}]}"#,
            )
            .unwrap())
        });
        let r = reconcile(
            &pool,
            root.path(),
            &media_root(&root),
            &crate::kroki::test_helpers::StubRenderer,
            &mgen,
            "",
        )
        .await
        .unwrap();
        assert!(
            r.media_error.is_some(),
            "per-image error surfaces in the report"
        );
        assert!(
            r.media_error.as_deref().unwrap().contains("1 image(s)"),
            "got: {:?}",
            r.media_error
        );
        assert_eq!(r.upserted, 1, "unit still upserts, degraded to /c/");
        assert_eq!(r.media_units, 0, "nothing was actually stored");
        let html: (String,) = sqlx::query_as("SELECT rendered_html FROM units")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert!(html.0.contains(r#"src="/c/blog/picpost/assets/pic.png""#));
        assert!(!html.0.contains("<picture>"));
        let (rows,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM media_images")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(rows, 0);
    }

    #[tokio::test]
    #[ignore = "requires `just dev-infra && just db-reset`"]
    async fn image_set_change_unlinks_replaced_variant_files() {
        let pool = pool().await;
        let root = TempDir::new().unwrap();
        let mroot = media_root(&root);
        let dir = root.path().join("blog/picpost");
        fs::create_dir_all(dir.join("assets")).unwrap();
        fs::write(dir.join("index.md"),
            "+++\ntitle = \"Pics\"\nlang = \"fr\"\ndate = 2026-08-21\n+++\n\n![alt](assets/pic.png)\n").unwrap();
        fs::write(dir.join("assets/pic.png"), b"png-bytes").unwrap();
        let mgen =
            crate::media::test_helpers::FnMediaGen(|_: &crate::media::Manifest| Ok(ok_report()));
        reconcile(
            &pool,
            root.path(),
            &mroot,
            &crate::kroki::test_helpers::StubRenderer,
            &mgen,
            "",
        )
        .await
        .unwrap();
        // simulate the first pass's files on disk (FnMediaGen writes nothing)
        let old = mroot.join("blog/picpost/h1-480.webp");
        fs::create_dir_all(old.parent().unwrap()).unwrap();
        fs::write(&old, b"variant").unwrap();
        // re-process with a changed image set (edit source -> dir hash changes)
        fs::write(dir.join("assets/pic.png"), b"OTHER").unwrap();
        let mgen2 =
            crate::media::test_helpers::FnMediaGen(|_: &crate::media::Manifest| Ok(ok_report2()));
        reconcile(
            &pool,
            root.path(),
            &mroot,
            &crate::kroki::test_helpers::StubRenderer,
            &mgen2,
            "",
        )
        .await
        .unwrap();
        assert!(
            !old.exists(),
            "replaced variant file unlinked with its rows"
        );
        let (variants,): (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM media_variants mv JOIN media_images mi ON mi.id = mv.image_id",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(variants, 2, "only the new set's rows remain");
    }

    #[tokio::test]
    #[ignore = "requires `just dev-infra && just db-reset`"]
    async fn text_only_reprocess_keeps_still_referenced_variant_files() {
        let pool = pool().await;
        let root = TempDir::new().unwrap();
        let mroot = media_root(&root);
        let dir = root.path().join("blog/picpost");
        fs::create_dir_all(dir.join("assets")).unwrap();
        fs::write(dir.join("index.md"),
            "+++\ntitle = \"Pics\"\nlang = \"fr\"\ndate = 2026-08-21\n+++\n\n![alt](assets/pic.png)\n").unwrap();
        fs::write(dir.join("assets/pic.png"), b"png-bytes").unwrap();
        let mgen =
            crate::media::test_helpers::FnMediaGen(|_: &crate::media::Manifest| Ok(ok_report()));
        reconcile(
            &pool,
            root.path(),
            &mroot,
            &crate::kroki::test_helpers::StubRenderer,
            &mgen,
            "",
        )
        .await
        .unwrap();
        // simulate the first pass's files on disk (FnMediaGen writes nothing)
        let live = mroot.join("blog/picpost/h1-480.webp");
        fs::create_dir_all(live.parent().unwrap()).unwrap();
        fs::write(&live, b"variant").unwrap();
        // text-only edit: same image bytes -> the tool reports the SAME
        // relpaths; the re-upsert replaces rows, not files (decision 20)
        fs::write(dir.join("index.md"),
            "+++\ntitle = \"Pics\"\nlang = \"fr\"\ndate = 2026-08-21\n+++\n\nNew body ![alt](assets/pic.png)\n").unwrap();
        let report = reconcile(
            &pool,
            root.path(),
            &mroot,
            &crate::kroki::test_helpers::StubRenderer,
            &mgen,
            "",
        )
        .await
        .unwrap();
        assert!(
            live.exists(),
            "still-referenced variant file must survive re-upsert"
        );
        let (variants,): (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM media_variants mv JOIN media_images mi ON mi.id = mv.image_id",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(variants, 4, "the identical image set's rows remain");
        assert_eq!(report.upserted, 1);
        assert_eq!(report.media_units, 1);
    }

    #[tokio::test]
    #[ignore = "requires `just dev-infra && just db-reset`"]
    async fn sweep_unlinks_variant_files() {
        let pool = pool().await;
        let root = TempDir::new().unwrap();
        let mroot = media_root(&root);
        let dir = root.path().join("blog/picpost");
        fs::create_dir_all(dir.join("assets")).unwrap();
        fs::write(dir.join("index.md"),
            "+++\ntitle = \"Pics\"\nlang = \"fr\"\ndate = 2026-08-21\n+++\n\n![alt](assets/pic.png)\n").unwrap();
        fs::write(dir.join("assets/pic.png"), b"png-bytes").unwrap();
        let mgen =
            crate::media::test_helpers::FnMediaGen(|_: &crate::media::Manifest| Ok(ok_report()));
        reconcile(
            &pool,
            root.path(),
            &mroot,
            &crate::kroki::test_helpers::StubRenderer,
            &mgen,
            "",
        )
        .await
        .unwrap();
        let file = mroot.join("blog/picpost/h1-480.webp");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, b"variant").unwrap();
        fs::remove_dir_all(root.path().join("blog/picpost")).unwrap();
        reconcile(
            &pool,
            root.path(),
            &mroot,
            &crate::kroki::test_helpers::StubRenderer,
            &mgen,
            "",
        )
        .await
        .unwrap();
        assert!(!file.exists(), "variant file GC'd with its rows");
        let (rows,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM media_images")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(rows, 0);
    }
}
