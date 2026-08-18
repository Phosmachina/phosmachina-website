use phos_core::UnitKind;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

/// One discovered content unit: `<root>/<kind>/<slug>/index.md` plus siblings.
#[derive(Debug, Clone)]
pub struct ScannedUnit {
    pub source_path: String,
    pub kind: UnitKind,
    pub slug: String,
    pub dir: PathBuf,
    pub unit_hash: String,
}

fn kind_from_dir(name: &str) -> Option<UnitKind> {
    match name {
        "blog" => Some(UnitKind::Blog),
        "docs" => Some(UnitKind::Docs),
        "art" => Some(UnitKind::Art),
        _ => None,
    }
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

/// Scan the content tree for units. Errors only on I/O failure; a missing
/// root yields an empty vec. Result sorted by source_path.
pub fn scan(root: &Path) -> std::io::Result<Vec<ScannedUnit>> {
    let mut units = Vec::new();
    for entry in WalkDir::new(root).min_depth(3).max_depth(3) {
        let entry = match entry {
            Ok(e) => e,
            Err(_) => continue, // unreadable entries are skipped; reconcile stays alive
        };
        if !entry.file_type().is_file() || entry.file_name() != "index.md" {
            continue;
        }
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
        units.push(ScannedUnit {
            source_path: format!("{kind_dir}/{slug}/index.md"),
            kind,
            slug: slug.into_owned(),
            unit_hash: hash_unit(&dir)?,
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
    }

    #[test]
    fn ignores_stray_files_and_unknown_roots() {
        let root = TempDir::new().unwrap();
        unit(&root, "blog", "kept", &front("fr"));
        fs::create_dir_all(root.path().join("blog").join("notes")).unwrap();
        fs::write(root.path().join("blog").join("loose.md"), "x").unwrap();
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
    fn missing_root_is_empty_not_error() {
        let root = TempDir::new().unwrap();
        let missing = root.path().join("nope");
        assert!(scan(&missing).unwrap().is_empty());
    }
}
