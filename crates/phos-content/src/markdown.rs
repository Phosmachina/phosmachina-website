use crate::kroki::DiagramRenderer;
use crate::scan::sha256_hex;
use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd, html};
use std::fmt::Write as _;

/// Per-render context: where assets live, how diagrams render, and which
/// diagram hashes are already stored (spec §5.1: render only on hash miss).
pub struct RenderCtx<'a> {
    pub asset_base: &'a str,
    pub kind: &'a str,
    pub slug: &'a str,
    pub renderer: &'a dyn DiagramRenderer,
    pub known_hashes: std::collections::HashSet<String>,
}

pub struct RenderedDiagram {
    pub hash: String,
    pub svg: String,
}

pub struct Rendered {
    pub html: String,
    /// Successfully rendered diagrams to persist (spec §5.3).
    pub diagrams: Vec<RenderedDiagram>,
    /// Every mermaid hash attempted, including degraded ones (retry bookkeeping).
    pub attempted_hashes: Vec<String>,
    pub warnings: Vec<String>,
}

impl Rendered {
    pub fn svg_pairs(&self) -> Vec<(String, String)> {
        self.diagrams
            .iter()
            .map(|d| (d.hash.clone(), d.svg.clone()))
            .collect()
    }
}

/// Local asset links (images only in B2) → `{asset_base}/c/{kind}/{slug}/{rel}`
/// (decision D18). Absolute, fragment, and URL-qualified dests pass through.
fn rewrite_image_dest(dest: &str, ctx: &RenderCtx<'_>) -> String {
    if dest.contains("://")
        || dest.starts_with('/')
        || dest.starts_with('#')
        || dest.starts_with("mailto:")
    {
        return dest.to_string();
    }
    let rel = dest.strip_prefix("./").unwrap_or(dest);
    format!("{}/c/{}/{}/{}", ctx.asset_base, ctx.kind, ctx.slug, rel)
}

/// Escape text for HTML output. pulldown-cmark 0.13 no longer exposes its
/// escape module, so this mirrors its table exactly: `& < > " '`.
fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            other => out.push(other),
        }
    }
    out
}

/// One mermaid block: hash the source; if the hash is already stored, emit the
/// <img> without calling the renderer (spec §5.1 "only on hash miss"); on
/// renderer success keep the SVG to persist; on failure degrade to <pre> and
/// record a warning (spec §5.3 — retried on the next scan).
fn render_diagram(source: &str, ctx: &RenderCtx<'_>, out: &mut Rendered) -> String {
    let hash = sha256_hex(source.as_bytes());
    out.attempted_hashes.push(hash.clone());
    if ctx.known_hashes.contains(&hash) {
        let mut tag = String::new();
        let _ = write!(
            tag,
            r#"<img src="{}/assets/diagrams/{}.svg" alt="diagram">"#,
            ctx.asset_base, hash
        );
        return tag;
    }
    match ctx.renderer.render(source) {
        Ok(svg) => {
            out.diagrams.push(RenderedDiagram {
                hash: hash.clone(),
                svg,
            });
            let mut tag = String::new();
            let _ = write!(
                tag,
                r#"<img src="{}/assets/diagrams/{}.svg" alt="diagram">"#,
                ctx.asset_base, hash
            );
            tag
        }
        Err(e) => {
            out.warnings
                .push(format!("diagram {hash} degraded to pre: {e}"));
            format!("<pre><code>{}</code></pre>", escape_html(source))
        }
    }
}

/// Markdown → HTML: tables on; local image dests rewritten; fenced `mermaid`
/// blocks replaced by rendered diagram <img>s.
pub fn render(body: &str, ctx: &RenderCtx<'_>) -> Rendered {
    let mut out = Rendered {
        html: String::new(),
        diagrams: Vec::new(),
        attempted_hashes: Vec::new(),
        warnings: Vec::new(),
    };
    let mut opts = Options::empty();
    opts.insert(Options::ENABLE_TABLES);

    let mut events: Vec<Event> = Vec::new();
    let mut in_mermaid = false;
    let mut code_text = String::new();
    for ev in Parser::new_ext(body, opts) {
        match ev {
            Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(lang)))
                if lang.as_ref() == "mermaid" =>
            {
                in_mermaid = true;
                code_text.clear();
            }
            Event::Text(t) if in_mermaid => code_text.push_str(&t),
            Event::End(TagEnd::CodeBlock) if in_mermaid => {
                in_mermaid = false;
                events.push(Event::Html(
                    render_diagram(&code_text, ctx, &mut out).into(),
                ));
            }
            Event::Start(Tag::Image {
                link_type,
                dest_url,
                title,
                id,
            }) => {
                let dest_url = rewrite_image_dest(&dest_url, ctx).into();
                events.push(Event::Start(Tag::Image {
                    link_type,
                    dest_url,
                    title,
                    id,
                }));
            }
            other if !in_mermaid => events.push(other),
            _ => {}
        }
    }
    html::push_html(&mut out.html, events.into_iter());
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kroki::DiagramError;
    use crate::kroki::test_helpers::StubRenderer;
    use insta::assert_snapshot;
    use std::collections::HashSet;

    fn ctx<'a>(asset_base: &'a str) -> RenderCtx<'a> {
        RenderCtx {
            asset_base,
            kind: "blog",
            slug: "hello",
            renderer: &StubRenderer,
            known_hashes: HashSet::new(),
        }
    }

    #[test]
    fn renders_basic_markdown_with_tables() {
        let out = render("# Title\n\n| a | b |\n|---|---|\n| 1 | 2 |\n", &ctx(""));
        assert!(out.html.contains("<table>"));
        assert_snapshot!(out.html);
    }

    #[test]
    fn rewrites_local_image_links_same_origin() {
        let out = render("![alt](./assets/pic.png \"title\")\n", &ctx(""));
        assert!(out.html.contains(r#"src="/c/blog/hello/assets/pic.png""#));
        assert_snapshot!(out.html);
    }

    #[test]
    fn rewrites_local_image_links_with_static_origin() {
        let out = render(
            "![alt](assets/pic.png)\n",
            &ctx("http://static.localhost:3000"),
        );
        assert!(
            out.html
                .contains(r#"src="http://static.localhost:3000/c/blog/hello/assets/pic.png""#)
        );
    }

    #[test]
    fn leaves_external_and_absolute_links_alone() {
        let out = render(
            "![a](https://x.test/i.png) ![b](/abs/i.png) ![c](#frag)\n[text](./page)\n",
            &ctx(""),
        );
        assert!(out.html.contains("https://x.test/i.png"));
        assert!(out.html.contains("/abs/i.png"));
        assert!(out.html.contains("#frag"));
        assert!(
            out.html.contains("./page"),
            "text links are NOT rewritten in B2"
        );
    }

    #[test]
    fn mermaid_block_becomes_img_and_returns_svg() {
        let src = "graph TD\n  A --> B\n";
        let out = render(&format!("```mermaid\n{src}```\n"), &ctx(""));
        let hash = sha256_hex(src.as_bytes());
        assert!(
            out.html
                .contains(&format!(r#"src="/assets/diagrams/{hash}.svg""#)),
            "html: {}",
            out.html
        );
        assert_eq!(out.attempted_hashes, vec![hash.clone()]);
        assert_eq!(out.diagrams.len(), 1);
        assert_eq!(out.diagrams[0].hash, hash);
        assert_eq!(out.diagrams[0].svg, "<svg>stub</svg>");
        assert!(out.warnings.is_empty());
        assert_snapshot!(out.html);
    }

    #[test]
    fn known_diagram_hash_skips_renderer() {
        use crate::kroki::test_helpers::FnRenderer;
        use std::sync::atomic::{AtomicUsize, Ordering};
        let calls = AtomicUsize::new(0);
        let renderer = FnRenderer(|src| {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(format!("<svg>{src}</svg>"))
        });
        let src = "graph TD\n  A --> B\n";
        let hash = crate::scan::sha256_hex(src.as_bytes());
        let ctx2 = RenderCtx {
            asset_base: "",
            kind: "blog",
            slug: "hello",
            renderer: &renderer,
            known_hashes: [hash.clone()].into(),
        };
        let out = render(&format!("```mermaid\n{src}```\n"), &ctx2);
        assert!(out.html.contains(&format!("/assets/diagrams/{hash}.svg")));
        assert_eq!(
            calls.load(Ordering::SeqCst),
            0,
            "known hash must not hit the renderer (spec 5.1)"
        );
        assert_eq!(out.diagrams.len(), 0, "nothing new to store");
        assert_eq!(out.attempted_hashes, vec![hash]);
    }

    #[test]
    fn failed_mermaid_degrades_to_pre_with_warning() {
        let renderer =
            crate::kroki::test_helpers::FnRenderer(|_| Err(DiagramError::Transport("down".into())));
        let ctx2 = RenderCtx {
            asset_base: "",
            kind: "blog",
            slug: "s",
            renderer: &renderer,
            known_hashes: Default::default(),
        };
        let out = render("```mermaid\ngraph TD\n  A --> B\n```\n", &ctx2);
        assert!(out.html.contains("<pre>"), "html: {}", out.html);
        assert!(out.html.contains("A --&gt; B"), "source is escaped");
        assert!(!out.html.contains("<img"));
        assert_eq!(out.diagrams.len(), 0);
        assert_eq!(out.attempted_hashes.len(), 1, "failed hash kept for retry");
        assert_eq!(out.warnings.len(), 1);
    }
}
