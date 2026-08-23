use phos_core::{Lang, UnitKind};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

/// One discovered content unit: an index file in `<root>/<kind>/<slug>/`
/// plus its sibling files. A slug dir is either monolingual (`index.md`,
/// one unit, lang from front-matter — D18) or bilingual
/// (`index.{fr,en}.md`, one unit per language, lang from the filename —
/// owner decision 2026-08-21).
#[derive(Debug, Clone)]
pub struct ScannedUnit {
    pub source_path: String,
    pub kind: UnitKind,
    pub slug: String,
    pub dir: PathBuf,
    /// Filename-declared lang for bilingual layouts (`index.{fr,en}.md`);
    /// `None` for plain `index.md`, whose lang comes from front-matter.
    pub lang: Option<Lang>,
    pub unit_hash: String,
    /// SHA-256 of this unit's OWN index file (decision 19 amended: gates
    /// `updated_at` bumps — the dir-wide `unit_hash` gates reprocessing).
    pub lang_hash: String,
}

impl ScannedUnit {
    /// The unit's own entry file inside `dir`: `index.md`, or the
    /// filename-declared `index.{fr,en}.md`.
    pub fn index_file(&self) -> String {
        match self.lang {
            Some(lang) => format!("index.{}.md", lang.as_str()),
            None => "index.md".to_string(),
        }
    }
}

/// Scan failures beyond I/O: bilingual-layout violations fail the whole
/// pass (owner decision 2026-08-21) instead of degrading per-unit.
#[derive(Debug, thiserror::Error)]
pub enum ScanError {
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(
        "ambiguous content layout in {dir}: {a} coexists with {b} — a slug dir uses either index.md or index.{{fr,en}}.md files, never both"
    )]
    Ambiguous { dir: String, a: String, b: String },
    #[error(
        "{path}: front-matter lang \"{front_matter}\" disagrees with filename lang \"{filename}\""
    )]
    LangMismatch {
        path: String,
        front_matter: String,
        filename: String,
    },
}

fn kind_from_dir(name: &str) -> Option<UnitKind> {
    match name {
        "blog" => Some(UnitKind::Blog),
        "docs" => Some(UnitKind::Docs),
        "art" => Some(UnitKind::Art),
        _ => None,
    }
}

/// Maps an index file name to its filename-declared lang: `None` for plain
/// `index.md`, `Some(_)` for `index.{fr,en}.md`, and not-an-index (outer
/// `None`) for everything else.
fn index_file_lang(name: &str) -> Option<Option<Lang>> {
    match name {
        "index.md" => Some(None),
        "index.fr.md" => Some(Some(Lang::Fr)),
        "index.en.md" => Some(Some(Lang::En)),
        _ => None,
    }
}

/// Front-matter `lang` of a language-suffixed index file, when present and
/// parseable. Only the `lang` key is examined: any other front-matter
/// problem stays a per-unit failure at upsert time — a bad file must not
/// abort the pass (spec §5.1).
fn front_matter_lang(file: &Path) -> std::io::Result<Option<Lang>> {
    let raw = std::fs::read_to_string(file)?;
    let Ok((matter, _)) = crate::front_matter::split_raw(&raw) else {
        return Ok(None); // delimiter problems fail per-unit at upsert time
    };
    #[derive(serde::Deserialize)]
    struct LangProbe {
        lang: Option<Lang>,
    }
    Ok(toml::from_str::<LangProbe>(&matter)
        .ok()
        .and_then(|probe| probe.lang))
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// Unit hash (spec §5.1): SHA-256 over every file in the unit dir, sorted by
/// relative path — relpath bytes, NUL, hex(SHA-256(file bytes)). Content, not
/// mtimes.
fn hash_unit(unit_dir: &Path) -> std::io::Result<String> {
    let mut per_file: BTreeMap<String, String> = BTreeMap::new();
    for entry in WalkDir::new(unit_dir) {
        let entry = entry.map_err(|e| std::io::Error::other(e))?;
        if !entry.file_type().is_file() {
            continue;
        }
        let rel = entry
            .path()
            .strip_prefix(unit_dir)
            .expect("walkdir yields paths under root")
            .to_string_lossy()
            .replace('\\', "/");
        let bytes = std::fs::read(entry.path())?;
        per_file.insert(rel, sha256_hex(&bytes));
    }
    let mut hasher = Sha256::new();
    for (rel, file_hash) in &per_file {
        hasher.update(rel.as_bytes());
        hasher.update([0u8]);
        hasher.update(file_hash.as_bytes());
    }
    Ok(hex::encode(hasher.finalize()))
}

/// Scan the content tree for units. Errors on I/O failure and on
/// bilingual-layout violations (ambiguous dir, front-matter/filename lang
/// disagreement); a missing root yields an empty vec. Result sorted by
/// source_path.
pub fn scan(root: &Path) -> Result<Vec<ScannedUnit>, ScanError> {
    let mut units = Vec::new();
    for entry in WalkDir::new(root).min_depth(3).max_depth(3) {
        let entry = match entry {
            Ok(e) => e,
            Err(_) => continue, // unreadable entries are skipped; reconcile stays alive
        };
        if !entry.file_type().is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy();
        let Some(file_lang) = index_file_lang(&name) else {
            continue;
        };
        let rel = match entry.path().strip_prefix(root) {
            Ok(r) => r,
            Err(_) => continue,
        };
        let mut comps = rel.components();
        let (Some(kind_dir), Some(slug), Some(_index)) = (comps.next(), comps.next(), comps.next())
        else {
            continue;
        };
        let (kind_dir, slug) = (
            kind_dir.as_os_str().to_string_lossy(),
            slug.as_os_str().to_string_lossy(),
        );
        let Some(kind) = kind_from_dir(&kind_dir) else {
            continue;
        };
        let dir = root.join(kind_dir.as_ref()).join(slug.as_ref());
        // A slug dir uses exactly one layout (owner decision 2026-08-21):
        // index.md alongside any index.{fr,en}.md is ambiguous.
        let conflicting = if file_lang.is_none() {
            ["index.fr.md", "index.en.md"]
                .into_iter()
                .find(|f| dir.join(f).is_file())
        } else if dir.join("index.md").is_file() {
            Some("index.md")
        } else {
            None
        };
        if let Some(other) = conflicting {
            return Err(ScanError::Ambiguous {
                dir: format!("{kind_dir}/{slug}"),
                a: name.into_owned(),
                b: other.to_string(),
            });
        }
        // Filename lang wins only when the front-matter does not contradict
        // it; disagreement is a scan error, absence is fine.
        if let Some(file_lang) = file_lang
            && let Some(fm_lang) = front_matter_lang(entry.path())?
            && fm_lang != file_lang
        {
            return Err(ScanError::LangMismatch {
                path: format!("{kind_dir}/{slug}/{name}"),
                front_matter: fm_lang.as_str().to_string(),
                filename: file_lang.as_str().to_string(),
            });
        }
        units.push(ScannedUnit {
            source_path: format!("{kind_dir}/{slug}/{name}"),
            kind,
            slug: slug.into_owned(),
            lang: file_lang,
            unit_hash: hash_unit(&dir)?,
            lang_hash: sha256_hex(&std::fs::read(entry.path())?),
            dir,
        });
    }
    units.sort_by(|a, b| a.source_path.cmp(&b.source_path));
    Ok(units)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    fn unit(root: &TempDir, kind: &str, slug: &str, front: &str) {
        let dir = root.path().join(kind).join(slug);
        fs::create_dir_all(dir.join("assets")).unwrap();
        fs::write(
            dir.join("index.md"),
            format!("{front}\n+++\n\nBody {slug}.\n"),
        )
        .unwrap();
        fs::write(dir.join("assets").join("pic.png"), b"png-bytes").unwrap();
    }

    fn front(lang: &str) -> String {
        format!("+++\ntitle = \"T\"\nlang = \"{lang}\"\ndate = 2026-01-01\n+++")
    }

    /// A language-suffixed index file (`index.fr.md` / `index.en.md`) in its
    /// own slug dir (bilingual layout, owner decision 2026-08-21).
    fn suffixed(root: &TempDir, kind: &str, slug: &str, file: &str, front: &str) {
        let dir = root.path().join(kind).join(slug);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(file), format!("{front}\n+++\n\nBody {slug}.\n")).unwrap();
    }

    #[test]
    fn discovers_units_of_every_kind_sorted() {
        let root = TempDir::new().unwrap();
        unit(&root, "docs", "zeta", &front("en"));
        unit(&root, "art", "mid", &front("fr"));
        unit(&root, "blog", "alpha", &front("fr"));
        let found = scan(root.path()).unwrap();
        let paths: Vec<&str> = found.iter().map(|u| u.source_path.as_str()).collect();
        assert_eq!(
            paths,
            [
                "art/mid/index.md",
                "blog/alpha/index.md",
                "docs/zeta/index.md"
            ]
        );
        assert_eq!(found[1].kind, UnitKind::Blog);
        assert_eq!(found[1].slug, "alpha");
        assert_eq!(found[1].lang, None, "plain index.md has no filename lang");
    }

    #[test]
    fn bilingual_dir_scans_one_unit_per_language() {
        let root = TempDir::new().unwrap();
        suffixed(&root, "blog", "hello", "index.fr.md", &front("fr"));
        suffixed(&root, "blog", "hello", "index.en.md", &front("en"));
        let found = scan(root.path()).unwrap();
        let paths: Vec<&str> = found.iter().map(|u| u.source_path.as_str()).collect();
        assert_eq!(paths, ["blog/hello/index.en.md", "blog/hello/index.fr.md"]);
        assert_eq!(found[0].lang, Some(Lang::En));
        assert_eq!(found[1].lang, Some(Lang::Fr));
        assert_eq!(
            found[0].unit_hash, found[1].unit_hash,
            "one slug dir, one unit hash over all its files"
        );
    }

    #[test]
    fn index_md_alongside_suffixed_index_is_an_error() {
        let root = TempDir::new().unwrap();
        unit(&root, "blog", "mixed", &front("fr"));
        suffixed(&root, "blog", "mixed", "index.en.md", &front("en"));
        let msg = scan(root.path()).unwrap_err().to_string();
        assert!(msg.contains("ambiguous"), "got: {msg}");
        assert!(msg.contains("blog/mixed"), "must name the dir: {msg}");
    }

    #[test]
    fn suffixed_file_with_disagreeing_front_matter_lang_is_an_error() {
        let root = TempDir::new().unwrap();
        // filename says en, front-matter says fr
        suffixed(&root, "docs", "oops", "index.en.md", &front("fr"));
        let msg = scan(root.path()).unwrap_err().to_string();
        assert!(msg.contains("disagree"), "got: {msg}");
        assert!(
            msg.contains("docs/oops/index.en.md"),
            "must name the file: {msg}"
        );
    }

    #[test]
    fn suffixed_file_without_front_matter_lang_uses_filename_lang() {
        let root = TempDir::new().unwrap();
        let no_lang = "+++\ntitle = \"T\"\ndate = 2026-01-01\n+++";
        suffixed(&root, "art", "piece", "index.fr.md", no_lang);
        let found = scan(root.path()).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].lang, Some(Lang::Fr));
        assert_eq!(found[0].source_path, "art/piece/index.fr.md");
    }

    #[test]
    fn ignores_stray_files_and_unknown_roots() {
        let root = TempDir::new().unwrap();
        unit(&root, "blog", "kept", &front("fr"));
        fs::create_dir_all(root.path().join("blog").join("notes")).unwrap();
        fs::write(root.path().join("blog").join("loose.md"), "x").unwrap();
        // only fr/en suffixes are bilingual index files — anything else is a stray
        fs::write(
            root.path().join("blog").join("kept").join("index.es.md"),
            "x",
        )
        .unwrap();
        fs::create_dir_all(root.path().join("drafts").join("d")).unwrap();
        fs::write(root.path().join("drafts").join("d").join("index.md"), "x").unwrap();
        let found = scan(root.path()).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].source_path, "blog/kept/index.md");
    }

    #[test]
    fn asset_change_changes_unit_hash() {
        let root = TempDir::new().unwrap();
        unit(&root, "blog", "a", &front("fr"));
        let h1 = scan(root.path()).unwrap()[0].unit_hash.clone();
        fs::write(
            root.path()
                .join("blog")
                .join("a")
                .join("assets")
                .join("pic.png"),
            b"OTHER",
        )
        .unwrap();
        let h2 = scan(root.path()).unwrap()[0].unit_hash.clone();
        assert_ne!(h1, h2);
    }

    #[test]
    fn hash_is_deterministic_across_identical_trees() {
        let a = TempDir::new().unwrap();
        let b = TempDir::new().unwrap();
        unit(&a, "blog", "same", &front("fr"));
        unit(&b, "blog", "same", &front("fr"));
        // different creation order of a second asset file
        fs::write(
            a.path()
                .join("blog")
                .join("same")
                .join("assets")
                .join("b.png"),
            b"1",
        )
        .unwrap();
        fs::write(
            b.path()
                .join("blog")
                .join("same")
                .join("assets")
                .join("a2.png"),
            b"1",
        )
        .unwrap();
        fs::write(
            a.path()
                .join("blog")
                .join("same")
                .join("assets")
                .join("a2.png"),
            b"1",
        )
        .unwrap();
        fs::write(
            b.path()
                .join("blog")
                .join("same")
                .join("assets")
                .join("b.png"),
            b"1",
        )
        .unwrap();
        assert_eq!(
            scan(a.path()).unwrap()[0].unit_hash,
            scan(b.path()).unwrap()[0].unit_hash
        );
    }

    #[test]
    fn lang_hash_tracks_own_index_file_only() {
        let root = TempDir::new().unwrap();
        suffixed(&root, "blog", "hello", "index.fr.md", &front("fr"));
        suffixed(&root, "blog", "hello", "index.en.md", &front("en"));
        let found = scan(root.path()).unwrap();
        // source_path sort: index.en.md first
        let (en_before, fr_before) = (found[0].lang_hash.clone(), found[1].lang_hash.clone());
        assert_ne!(en_before, fr_before, "two different files, two lang hashes");
        // edit ONLY the fr file: fr lang_hash + both unit hashes change, en lang_hash does not
        fs::write(
            root.path().join("blog/hello/index.fr.md"),
            "+++\ntitle = \"B\"\nlang = \"fr\"\ndate = 2026-01-01\n+++\n\nChangé\n",
        )
        .unwrap();
        let (unit_before_en, unit_before_fr) =
            (found[0].unit_hash.clone(), found[1].unit_hash.clone());
        let after = scan(root.path()).unwrap();
        assert_eq!(after[0].lang_hash, en_before, "en file untouched");
        assert_ne!(after[1].lang_hash, fr_before, "fr file edited");
        assert_ne!(
            after[0].unit_hash, unit_before_en,
            "dir-wide hash covers both"
        );
        assert_ne!(
            after[1].unit_hash, unit_before_fr,
            "dir-wide hash covers both"
        );
    }

    #[test]
    fn missing_root_is_empty_not_error() {
        let root = TempDir::new().unwrap();
        let missing = root.path().join("nope");
        assert!(scan(&missing).unwrap().is_empty());
    }
}
