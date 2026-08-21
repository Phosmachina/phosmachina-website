//! URL language handling (owner decision 2026-08-21): every public page
//! exists under BOTH `/fr/…` and `/en/…`; `/` redirects by Accept-Language.

use crate::state::AppState;
use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use chrono::Datelike;
pub use phos_core::Lang;

/// Owner decision 2026-08-21: / redirects by Accept-Language, default fr.
/// First tag whose primary subtag is fr or en wins.
pub fn negotiate_lang(accept: Option<&str>) -> Lang {
    let Some(accept) = accept else {
        return Lang::Fr;
    };
    for part in accept.split(',') {
        let tag = part.split(';').next().unwrap_or("").trim();
        let primary = tag.split('-').next().unwrap_or("").to_ascii_lowercase();
        match primary.as_str() {
            "fr" => return Lang::Fr,
            "en" => return Lang::En,
            _ => {}
        }
    }
    Lang::Fr
}

const MONTHS_FR: [&str; 12] = [
    "janvier",
    "février",
    "mars",
    "avril",
    "mai",
    "juin",
    "juillet",
    "août",
    "septembre",
    "octobre",
    "novembre",
    "décembre",
];
const MONTHS_EN: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

pub fn nice_date(d: &chrono::NaiveDate, lang: &Lang) -> String {
    let m = d.month0() as usize;
    match lang {
        Lang::Fr => format!("{} {} {}", d.day(), MONTHS_FR[m], d.year()),
        Lang::En => format!("{} {}, {}", MONTHS_EN[m], d.day(), d.year()),
    }
}

/// URL prefix for a language ("/fr" | "/en") — owner decision 2026-08-21.
pub fn prefix(lang: &Lang) -> &'static str {
    match lang {
        Lang::Fr => "/fr",
        Lang::En => "/en",
    }
}

/// Path-prefix extractor: /en… → En, /fr… → Fr; anything else is a 404.
impl FromRequestParts<AppState> for Lang {
    type Rejection = (axum::http::StatusCode, &'static str);

    async fn from_request_parts(parts: &mut Parts, _: &AppState) -> Result<Self, Self::Rejection> {
        let p = parts.uri.path();
        if p == "/en" || p.starts_with("/en/") {
            Ok(Lang::En)
        } else if p == "/fr" || p.starts_with("/fr/") {
            Ok(Lang::Fr)
        } else {
            Err((axum::http::StatusCode::NOT_FOUND, "unknown language prefix"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use phos_core::Lang;

    #[test]
    fn negotiate_picks_first_matching_tag() {
        assert_eq!(negotiate_lang(Some("fr-FR,fr;q=0.9,en;q=0.8")), Lang::Fr);
        assert_eq!(negotiate_lang(Some("en-GB,en;q=0.9,fr;q=0.5")), Lang::En);
        assert_eq!(
            negotiate_lang(Some("de-DE,de;q=0.9")),
            Lang::Fr,
            "unrelated -> default fr"
        );
        assert_eq!(negotiate_lang(None), Lang::Fr);
        assert_eq!(negotiate_lang(Some("garbage,,,;q=")), Lang::Fr);
    }

    #[test]
    fn nice_date_formats_per_language() {
        let d = chrono::NaiveDate::from_ymd_opt(2026, 8, 17).unwrap();
        assert_eq!(nice_date(&d, &Lang::Fr), "17 août 2026");
        assert_eq!(nice_date(&d, &Lang::En), "Aug 17, 2026");
    }
}
