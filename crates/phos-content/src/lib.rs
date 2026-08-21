//! Content ingestion pipeline (spec §5.1). Implemented in plan B2.

pub mod front_matter;
pub mod kroki;
pub mod markdown;
pub mod media;
pub mod queries;
pub mod reconcile;
pub mod scan;
pub mod store;

#[cfg(test)]
mod tests {
    #[test]
    fn crate_wires_up() {
        let unit = phos_core::Unit {
            source_path: "blog/hello/index.md".into(),
            kind: phos_core::UnitKind::Blog,
            slug: "hello".into(),
            lang: phos_core::Lang::En,
            title: "Hello".into(),
            published_at: chrono::NaiveDate::from_ymd_opt(2026, 8, 17).unwrap(),
            tags: vec![],
            draft: false,
        };
        assert_eq!(unit.slug, "hello");
    }
}
