//! Shared domain types (spec §7). Configuration arrives in Task 2.

pub mod config;

/// A content unit as stored in Postgres (spec §5.1). The ingestion
/// pipeline (B2) fills these; pages (B3) read them.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Unit {
    pub source_path: String,
    pub kind: UnitKind,
    pub slug: String,
    pub lang: Lang,
    pub title: String,
    pub published_at: chrono::NaiveDate,
    pub tags: Vec<String>,
    pub draft: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UnitKind {
    Blog,
    Docs,
    Art,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Lang {
    Fr,
    En,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn domain_types_wire_up() {
        let unit = Unit {
            source_path: "art/piece/index.md".into(),
            kind: UnitKind::Art,
            slug: "piece".into(),
            lang: Lang::Fr,
            title: "Pièce".into(),
            published_at: chrono::NaiveDate::from_ymd_opt(2026, 8, 17).unwrap(),
            tags: vec!["sketch".into()],
            draft: true,
        };
        assert_eq!(unit.kind, UnitKind::Art);
        assert_eq!(unit.lang, Lang::Fr);
        assert!(unit.draft);
        assert_eq!(unit.tags, vec!["sketch".to_string()]);
    }
}
