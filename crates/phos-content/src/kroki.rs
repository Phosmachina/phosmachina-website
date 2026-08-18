/// Server-side diagram rendering (spec §5.3). Implemented by Kroki over HTTP;
/// stubbed in tests so nothing below this trait needs the network.
pub trait DiagramRenderer {
    /// Render diagram source (mermaid) to an SVG string.
    fn render(&self, source: &str) -> Result<String, DiagramError>;
}

/// Kroki over HTTP (spec §5.3, decision 6: ureq + rustls; ingestion is a
/// background task so blocking is fine).
pub struct KrokiRenderer {
    base: String,
    agent: ureq::Agent,
}

impl KrokiRenderer {
    pub fn new(base: impl Into<String>) -> Self {
        // ureq 3 sets no timeouts by default: a hung Kroki (port open, no
        // response) would block render() forever, defeating the
        // degrade-to-<pre> + next-scan-retry design (spec §5.3).
        let config = ureq::Agent::config_builder()
            .timeout_global(Some(std::time::Duration::from_secs(30)))
            .build();
        Self {
            base: base.into(),
            agent: ureq::Agent::new_with_config(config),
        }
    }
}

impl DiagramRenderer for KrokiRenderer {
    fn render(&self, source: &str) -> Result<String, DiagramError> {
        let mut resp = self
            .agent
            .post(format!("{}/mermaid/svg", self.base))
            .send(source)
            .map_err(|e| match e {
                ureq::Error::StatusCode(code) => DiagramError::Status(code),
                other => DiagramError::Transport(other.to_string()),
            })?;
        let body = resp
            .body_mut()
            .read_to_string()
            .map_err(|e| DiagramError::Read(e.to_string()))?;
        Ok(body)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum DiagramError {
    #[error("renderer returned status {0}")]
    Status(u16),
    #[error("renderer transport error: {0}")]
    Transport(String),
    #[error("renderer response read error: {0}")]
    Read(String),
}

#[cfg(test)]
pub(crate) mod test_helpers {
    use super::*;

    /// Always succeeds with a fixed SVG (hash-independent).
    pub(crate) struct StubRenderer;
    impl DiagramRenderer for StubRenderer {
        fn render(&self, _source: &str) -> Result<String, DiagramError> {
            Ok("<svg>stub</svg>".into())
        }
    }

    /// Closure-backed renderer for scripted success/failure sequences.
    pub(crate) struct FnRenderer<F: Fn(&str) -> Result<String, DiagramError>>(pub F);
    impl<F: Fn(&str) -> Result<String, DiagramError>> DiagramRenderer for FnRenderer<F> {
        fn render(&self, source: &str) -> Result<String, DiagramError> {
            (self.0)(source)
        }
    }
}

#[cfg(test)]
mod kroki_tests {
    use super::*;

    #[test]
    fn unreachable_base_is_a_transport_error() {
        let r = KrokiRenderer::new("http://127.0.0.1:1");
        let err = r.render("graph TD\n A-->B\n").unwrap_err();
        assert!(matches!(err, DiagramError::Transport(_)), "got: {err}");
    }

    #[tokio::test]
    #[ignore = "requires `just dev-infra --profile diagrams`"]
    async fn live_kroki_renders_mermaid_svg() {
        let r = KrokiRenderer::new("http://localhost:8000");
        let svg = r
            .render("graph TD\n  A --> B\n")
            .expect("kroki up? just dev-infra --profile diagrams");
        assert!(
            svg.trim_start().starts_with("<svg"),
            "got: {}",
            &svg[..svg.len().min(80)]
        );
    }
}
