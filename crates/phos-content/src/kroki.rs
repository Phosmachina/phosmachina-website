/// Server-side diagram rendering (spec §5.3). Implemented by Kroki over HTTP;
/// stubbed in tests so nothing below this trait needs the network.
pub trait DiagramRenderer {
    /// Render diagram source (mermaid) to an SVG string.
    fn render(&self, source: &str) -> Result<String, DiagramError>;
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
