use std::net::SocketAddr;
use std::path::PathBuf;

/// Env-based configuration (spec §7: phos-core owns config; no `config` crate).
#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    pub database_url: String,
    pub content_dir: PathBuf,
    pub media_dir: PathBuf,
    pub media_gen_bun: String,
    pub media_gen_tool: String,
    /// Hard timeout for one media-gen spawn, in seconds. A bulk first pass
    /// over a large image tree can exceed the default — raise it then.
    pub media_gen_timeout_secs: u64,
    pub kroki_url: String,
    pub bind: SocketAddr,
    pub dev: bool,
    pub static_origin: Option<String>,
    pub public_origin: String,
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("missing required env var: {0}")]
    Missing(&'static str),
    #[error("invalid value for {0}: {1}")]
    Invalid(&'static str, String),
}

impl Config {
    /// Reads configuration from process environment variables.
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_lookup(|key| std::env::var(key).ok())
    }

    /// Reads configuration through a lookup function so tests never touch
    /// process env. Required: `DATABASE_URL`. Optional with defaults:
    /// `CONTENT_DIR` (content), `MEDIA_DIR` (media), `MEDIA_GEN_BUN` (bun),
    /// `MEDIA_GEN_TOOL` (tools/media-gen.ts), `MEDIA_GEN_TIMEOUT_SECS`
    /// (120), `KROKI_URL`
    /// (http://localhost:8000), `PHOS_BIND` (127.0.0.1:3000), `PHOS_DEV` (0),
    /// `PUBLIC_ORIGIN` (http://localhost:3000), `STATIC_ORIGIN` (unset).
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        let database_url = lookup("DATABASE_URL").ok_or(ConfigError::Missing("DATABASE_URL"))?;
        let bind = match lookup("PHOS_BIND") {
            Some(raw) => raw
                .parse()
                .map_err(|_| ConfigError::Invalid("PHOS_BIND", raw.clone()))?,
            None => "127.0.0.1:3000"
                .parse()
                .expect("static bind address is valid"),
        };
        let media_gen_timeout_secs = match lookup("MEDIA_GEN_TIMEOUT_SECS") {
            Some(raw) => raw
                .parse::<u64>()
                .map_err(|_| ConfigError::Invalid("MEDIA_GEN_TIMEOUT_SECS", raw.clone()))?,
            None => 120,
        };
        Ok(Config {
            database_url,
            content_dir: lookup("CONTENT_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("content")),
            media_dir: lookup("MEDIA_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("media")),
            media_gen_bun: lookup("MEDIA_GEN_BUN").unwrap_or_else(|| "bun".into()),
            media_gen_tool: lookup("MEDIA_GEN_TOOL").unwrap_or_else(|| "tools/media-gen.ts".into()),
            media_gen_timeout_secs,
            kroki_url: lookup("KROKI_URL").unwrap_or_else(|| "http://localhost:8000".into()),
            bind,
            dev: lookup("PHOS_DEV").map(|v| v == "1").unwrap_or(false),
            static_origin: lookup("STATIC_ORIGIN"),
            public_origin: lookup("PUBLIC_ORIGIN")
                .unwrap_or_else(|| "http://localhost:3000".into()),
        })
    }

    /// Prefix for asset URLs (spec §5.4): the configured static origin,
    /// or "" for same-origin paths.
    pub fn asset_base(&self) -> &str {
        self.static_origin.as_deref().unwrap_or("")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_map() -> Vec<(&'static str, String)> {
        vec![(
            "DATABASE_URL",
            "postgres://phos:password@localhost:5432/phosmachina".into(),
        )]
    }

    fn lookup_from(map: Vec<(&'static str, String)>) -> impl Fn(&str) -> Option<String> {
        move |key| map.iter().find(|(k, _)| *k == key).map(|(_, v)| v.clone())
    }

    #[test]
    fn defaults_are_applied_for_optional_vars() {
        let cfg = Config::from_lookup(lookup_from(base_map())).unwrap();
        assert_eq!(
            cfg.database_url,
            "postgres://phos:password@localhost:5432/phosmachina"
        );
        assert_eq!(cfg.content_dir, PathBuf::from("content"));
        assert_eq!(cfg.media_dir, PathBuf::from("media"));
        assert_eq!(cfg.media_gen_bun, "bun");
        assert_eq!(cfg.media_gen_tool, "tools/media-gen.ts");
        assert_eq!(cfg.media_gen_timeout_secs, 120);
        assert_eq!(cfg.kroki_url, "http://localhost:8000");
        assert_eq!(cfg.bind, "127.0.0.1:3000".parse::<SocketAddr>().unwrap());
        assert!(!cfg.dev);
        assert_eq!(cfg.public_origin, "http://localhost:3000");
    }

    #[test]
    fn public_origin_defaults_and_overrides() {
        let cfg = Config::from_lookup(lookup_from(base_map())).unwrap();
        assert_eq!(cfg.public_origin, "http://localhost:3000");
        let mut map = base_map();
        map.push(("PUBLIC_ORIGIN", "https://phosmachina.com".into()));
        let cfg = Config::from_lookup(lookup_from(map)).unwrap();
        assert_eq!(cfg.public_origin, "https://phosmachina.com");
    }

    #[test]
    fn overrides_are_honoured() {
        let mut map = base_map();
        map.push(("CONTENT_DIR", "/tmp/c".into()));
        map.push(("MEDIA_DIR", "/tmp/m".into()));
        map.push(("MEDIA_GEN_BUN", "/usr/local/bin/bun".into()));
        map.push(("MEDIA_GEN_TOOL", "/opt/media-gen.ts".into()));
        map.push(("MEDIA_GEN_TIMEOUT_SECS", "600".into()));
        map.push(("KROKI_URL", "http://kroki:8000".into()));
        map.push(("PHOS_BIND", "0.0.0.0:8080".into()));
        map.push(("PHOS_DEV", "1".into()));
        let cfg = Config::from_lookup(lookup_from(map)).unwrap();
        assert_eq!(cfg.content_dir, PathBuf::from("/tmp/c"));
        assert_eq!(cfg.media_dir, PathBuf::from("/tmp/m"));
        assert_eq!(cfg.media_gen_bun, "/usr/local/bin/bun");
        assert_eq!(cfg.media_gen_tool, "/opt/media-gen.ts");
        assert_eq!(cfg.media_gen_timeout_secs, 600);
        assert_eq!(cfg.kroki_url, "http://kroki:8000");
        assert_eq!(cfg.bind, "0.0.0.0:8080".parse::<SocketAddr>().unwrap());
        assert!(cfg.dev);
    }

    #[test]
    fn missing_database_url_is_an_error() {
        let err = Config::from_lookup(|_| None).unwrap_err();
        assert!(matches!(err, ConfigError::Missing("DATABASE_URL")));
    }

    #[test]
    fn bad_bind_address_is_an_error() {
        let mut map = base_map();
        map.push(("PHOS_BIND", "not-an-addr".into()));
        let err = Config::from_lookup(lookup_from(map)).unwrap_err();
        assert!(matches!(err, ConfigError::Invalid("PHOS_BIND", _)));
        assert!(err.to_string().contains("PHOS_BIND"));
    }

    #[test]
    fn bad_media_gen_timeout_is_an_error() {
        let mut map = base_map();
        map.push(("MEDIA_GEN_TIMEOUT_SECS", "soon".into()));
        let err = Config::from_lookup(lookup_from(map)).unwrap_err();
        assert!(matches!(
            err,
            ConfigError::Invalid("MEDIA_GEN_TIMEOUT_SECS", _)
        ));
        assert!(err.to_string().contains("MEDIA_GEN_TIMEOUT_SECS"));
    }

    #[test]
    fn static_origin_defaults_to_none_and_asset_base_is_same_origin() {
        let cfg = Config::from_lookup(lookup_from(base_map())).unwrap();
        assert_eq!(cfg.static_origin, None);
        assert_eq!(cfg.asset_base(), "");
    }

    #[test]
    fn static_origin_is_honoured_by_asset_base() {
        let mut map = base_map();
        map.push(("STATIC_ORIGIN", "http://static.localhost:3000".into()));
        let cfg = Config::from_lookup(lookup_from(map)).unwrap();
        assert_eq!(
            cfg.static_origin.as_deref(),
            Some("http://static.localhost:3000")
        );
        assert_eq!(cfg.asset_base(), "http://static.localhost:3000");
    }
}
