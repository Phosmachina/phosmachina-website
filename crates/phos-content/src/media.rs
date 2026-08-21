//! media-gen subprocess boundary (spec §6, decision 20): the bun+sharp tool
//! is a pure file transformer. This module owns the manifest/report JSON
//! contract, the MediaGen trait (stubbed in tests), the bun-spawning
//! implementation, and the raster-extension policy shared with reconcile.

use serde::{Deserialize, Serialize};
use std::io::Write as _;
use std::path::{Path, PathBuf};

/// Variant widths (decision 20). Carried in the manifest so the tool stays
/// policy-free.
pub const WIDTHS: [u32; 4] = [480, 960, 1600, 2400];

/// camelCase on the wire: the bun tool reads `mediaRoot` (Task 2 contract).
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Manifest {
    pub media_root: PathBuf,
    pub widths: Vec<u32>,
    pub jobs: Vec<MediaJob>,
}

#[derive(Serialize)]
pub struct MediaJob {
    pub kind: String,
    pub slug: String,
    pub dir: PathBuf,
    /// Unit-relative raster paths.
    pub images: Vec<String>,
}

#[derive(Deserialize)]
pub struct Report {
    pub units: Vec<UnitMedia>,
}

#[derive(Deserialize)]
pub struct UnitMedia {
    pub kind: String,
    pub slug: String,
    pub images: Vec<ImageMedia>,
}

#[derive(Deserialize)]
pub struct ImageMedia {
    pub relpath: String,
    pub hash: String,
    pub variants: Vec<VariantMedia>,
    pub error: Option<String>,
}

#[derive(Deserialize)]
pub struct VariantMedia {
    pub width: i32,
    pub format: String,
    /// Media-root-relative: `{kind}/{slug}/{hash}-{width}.{ext}`.
    pub relpath: String,
}

/// Blocking transformer boundary (mirrors DiagramRenderer: ingestion runs
/// on the blocking pool inside spawn_blocking).
pub trait MediaGen: Send + Sync {
    fn generate(&self, manifest: &Manifest) -> Result<Report, String>;
}

/// Spawns `bun <tool>` once per pass: manifest JSON on stdin, report JSON on
/// stdout. Polls with a hard timeout so a hung tool cannot stall the
/// serialized reconcile loop forever.
pub struct BunMediaGen {
    pub bun: String,
    pub tool: String,
    pub timeout: std::time::Duration,
}

impl Default for BunMediaGen {
    fn default() -> Self {
        Self {
            bun: "bun".into(),
            tool: "tools/media-gen.ts".into(),
            timeout: std::time::Duration::from_secs(120),
        }
    }
}

impl MediaGen for BunMediaGen {
    fn generate(&self, manifest: &Manifest) -> Result<Report, String> {
        let json =
            serde_json::to_string(manifest).map_err(|e| format!("manifest serialize: {e}"))?;
        let mut child = std::process::Command::new(&self.bun)
            .arg(&self.tool)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::inherit())
            .spawn()
            .map_err(|e| format!("spawn {} {}: {e}", self.bun, self.tool))?;
        // Write stdin via a taken handle, then drop it for EOF — a large
        // manifest must not deadlock against the child's unread stdout.
        {
            let mut stdin = child.stdin.take().ok_or("no stdin pipe")?;
            stdin
                .write_all(json.as_bytes())
                .map_err(|e| format!("stdin write: {e}"))?;
        }
        let deadline = std::time::Instant::now() + self.timeout;
        loop {
            match child.try_wait().map_err(|e| format!("wait: {e}"))? {
                Some(status) if status.success() => break,
                Some(status) => return Err(format!("media-gen exited {status}")),
                None if std::time::Instant::now() >= deadline => {
                    let _ = child.kill();
                    return Err(format!("media-gen timed out after {:?}", self.timeout));
                }
                None => std::thread::sleep(std::time::Duration::from_millis(100)),
            }
        }
        let out = child
            .wait_with_output()
            .map_err(|e| format!("read stdout: {e}"))?;
        serde_json::from_slice(&out.stdout).map_err(|e| format!("report parse: {e}"))
    }
}

/// Raster inputs media-gen understands (decision 20); gif/svg/anything else
/// stays a plain /c/ image.
pub fn is_raster_ext(rel: &str) -> bool {
    matches!(
        rel.rsplit('.')
            .next()
            .unwrap_or("")
            .to_ascii_lowercase()
            .as_str(),
        "jpg" | "jpeg" | "png" | "webp" | "avif"
    )
}

/// Sorted unit-relative paths of raster files under a unit dir.
pub fn raster_files(unit_dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    for entry in walkdir::WalkDir::new(unit_dir) {
        let Ok(entry) = entry else { continue };
        if !entry.file_type().is_file() {
            continue;
        }
        let rel = entry
            .path()
            .strip_prefix(unit_dir)
            .expect("walkdir yields paths under root")
            .to_string_lossy()
            .replace('\\', "/");
        if is_raster_ext(&rel) {
            out.push(rel);
        }
    }
    out.sort();
    out
}

#[cfg(test)]
pub mod test_helpers {
    use super::*;

    pub struct StubMediaGen;

    impl MediaGen for StubMediaGen {
        fn generate(&self, _manifest: &Manifest) -> Result<Report, String> {
            Ok(Report { units: vec![] })
        }
    }

    pub struct FnMediaGen<F>(pub F);

    impl<F> MediaGen for FnMediaGen<F>
    where
        F: Fn(&Manifest) -> Result<Report, String> + Send + Sync,
    {
        fn generate(&self, manifest: &Manifest) -> Result<Report, String> {
            (self.0)(manifest)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raster_extension_policy() {
        for yes in ["a.jpg", "b.JPEG", "c.png", "d.webp", "e.avif", "x/y/z.jpeg"] {
            assert!(is_raster_ext(yes), "{yes}");
        }
        for no in ["a.gif", "b.svg", "c.md", "noext", "d.jpgx"] {
            assert!(!is_raster_ext(no), "{no}");
        }
    }

    #[test]
    fn raster_files_sorted_relative_paths() {
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = tmp.path().join("blog/hello");
        std::fs::create_dir_all(dir.join("assets")).unwrap();
        std::fs::write(dir.join("assets/b.png"), b"1").unwrap();
        std::fs::write(dir.join("assets/a.gif"), b"1").unwrap();
        std::fs::write(dir.join("index.md"), b"1").unwrap();
        assert_eq!(raster_files(&dir), vec!["assets/b.png".to_string()]);
    }

    #[test]
    fn manifest_serializes_camel_case_matching_the_tool() {
        let m = Manifest {
            media_root: "/m".into(),
            widths: WIDTHS.to_vec(),
            jobs: vec![MediaJob {
                kind: "blog".into(),
                slug: "s".into(),
                dir: "/c".into(),
                images: vec!["assets/pic.jpg".into()],
            }],
        };
        let json = serde_json::to_string(&m).unwrap();
        assert!(json.contains("\"mediaRoot\""), "got: {json}");
        assert!(json.contains("\"jobs\""));
    }

    #[test]
    fn report_parses_the_tool_shape() {
        let raw = r#"{"units":[{"kind":"blog","slug":"hello","images":[
            {"relpath":"assets/pic.jpg","hash":"h1","error":null,
             "variants":[{"width":480,"format":"webp","relpath":"blog/hello/h1-480.webp"}]}]}]}"#;
        let r: Report = serde_json::from_str(raw).unwrap();
        assert_eq!(
            r.units[0].images[0].variants[0].relpath,
            "blog/hello/h1-480.webp"
        );
    }

    #[test]
    fn bun_spawn_failure_is_an_err_not_a_panic() {
        let g = BunMediaGen {
            bun: "/nonexistent/bun".into(),
            tool: "x.ts".into(),
            ..Default::default()
        };
        assert!(
            MediaGen::generate(
                &g,
                &Manifest {
                    media_root: "/m".into(),
                    widths: vec![],
                    jobs: vec![]
                }
            )
            .is_err()
        );
    }
}
