use phos_core::Lang;

/// TOML front-matter for one unit (spec §6, decision D18).
#[derive(Debug, Clone, PartialEq, serde::Deserialize)]
pub struct FrontMatter {
    pub title: String,
    pub lang: Lang,
    #[serde(deserialize_with = "deserialize_naive_date")]
    pub date: chrono::NaiveDate,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub draft: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum FrontMatterError {
    #[error("missing opening +++ delimiter")]
    MissingOpening,
    #[error("missing closing +++ delimiter")]
    MissingClosing,
    #[error("invalid TOML front-matter: {0}")]
    Parse(String),
}

/// Bridges TOML dates into `chrono::NaiveDate`. toml 0.9 surfaces native TOML
/// dates (`2026-08-17`) as a `Datetime` map, which chrono's string-only
/// deserializer rejects; plain date strings are also accepted.
fn deserialize_naive_date<'de, D>(d: D) -> Result<chrono::NaiveDate, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = match serde::Deserialize::deserialize(d)? {
        toml::Value::Datetime(dt) => dt.to_string(),
        toml::Value::String(s) => s,
        other => {
            return Err(serde::de::Error::custom(format!(
                "invalid date value: {other:?}"
            )));
        }
    };
    chrono::NaiveDate::parse_from_str(&raw, "%Y-%m-%d").map_err(serde::de::Error::custom)
}

/// Splits `+++`-delimited TOML front-matter (decision D18) from the Markdown
/// body. The opening delimiter must be the file's first line; the body keeps
/// everything after the closing delimiter line.
pub fn split_front_matter(raw: &str) -> Result<(FrontMatter, String), FrontMatterError> {
    let mut lines = raw.lines();
    match lines.next() {
        Some(first) if first.trim_end() == "+++" => {}
        _ => return Err(FrontMatterError::MissingOpening),
    }
    let mut matter_lines: Vec<&str> = Vec::new();
    let mut body_lines: Vec<&str> = Vec::new();
    let mut closed = false;
    for line in lines {
        if !closed {
            if line.trim_end() == "+++" {
                closed = true;
            } else {
                matter_lines.push(line);
            }
        } else {
            body_lines.push(line);
        }
    }
    if !closed {
        return Err(FrontMatterError::MissingClosing);
    }
    let fm: FrontMatter = toml::from_str(&matter_lines.join("\n"))
        .map_err(|e| FrontMatterError::Parse(e.to_string()))?;
    let mut body = body_lines.join("\n");
    if !body.is_empty() {
        body.push('\n');
    }
    Ok((fm, body))
}

#[cfg(test)]
mod tests {
    use super::*;

    const VALID: &str = "+++\ntitle = \"Hello\"\nlang = \"fr\"\ndate = 2026-08-17\ntags = [\"rust\", \"web\"]\ndraft = false\n+++\n\n# Body\n\nText.\n";

    #[test]
    fn parses_valid_front_matter_and_returns_body() {
        let (fm, body) = split_front_matter(VALID).unwrap();
        assert_eq!(fm.title, "Hello");
        assert_eq!(fm.lang, Lang::Fr);
        assert_eq!(fm.date.to_string(), "2026-08-17");
        assert_eq!(fm.tags, vec!["rust", "web"]);
        assert!(!fm.draft);
        assert!(body.contains("# Body"));
        assert!(!body.contains("title"));
    }

    #[test]
    fn tags_and_draft_default() {
        let (fm, _) =
            split_front_matter("+++\ntitle = \"T\"\nlang = \"en\"\ndate = 2026-01-02\n+++\nbody")
                .unwrap();
        assert!(fm.tags.is_empty());
        assert!(!fm.draft);
        assert_eq!(fm.lang, Lang::En);
    }

    #[test]
    fn missing_title_is_a_parse_error() {
        let err =
            split_front_matter("+++\nlang = \"en\"\ndate = 2026-01-02\n+++\nbody").unwrap_err();
        assert!(err.to_string().contains("title"), "got: {err}");
        assert!(matches!(err, FrontMatterError::Parse(_)));
    }

    #[test]
    fn invalid_lang_is_a_parse_error() {
        let err =
            split_front_matter("+++\ntitle = \"T\"\nlang = \"de\"\ndate = 2026-01-02\n+++\nbody")
                .unwrap_err();
        assert!(matches!(err, FrontMatterError::Parse(_)));
    }

    #[test]
    fn missing_opening_delimiter() {
        assert!(matches!(
            split_front_matter("title = \"T\"\n"),
            Err(FrontMatterError::MissingOpening)
        ));
    }

    #[test]
    fn missing_closing_delimiter() {
        let err = split_front_matter("+++\ntitle = \"T\"\nlang = \"en\"\ndate = 2026-01-02\n");
        assert!(matches!(err, Err(FrontMatterError::MissingClosing)));
    }
}
