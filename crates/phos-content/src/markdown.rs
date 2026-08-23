use crate::kroki::DiagramRenderer;
use crate::scan::sha256_hex;
use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd, html};
use std::collections::HashMap;
use std::fmt::Write as _;

/// One generated variant of a unit-local image (decision 20): the served
/// URL plus its intrinsic width.
pub struct VariantInfo {
    pub width: u32,
    pub format: String,
    pub url: String,
}

/// Variants available for one unit-relative image path. Built by reconcile
/// from the media-gen report; empty variants ⇒ plain /c/ <img>.
pub struct ImageVariants {
    pub hash: String,
    pub variants: Vec<VariantInfo>,
}

/// Per-render context: where assets live, how diagrams render, and which
/// diagram hashes are already stored (spec §5.1: render only on hash miss).
pub struct RenderCtx<'a> {
    pub asset_base: &'a str,
    pub kind: &'a str,
    pub slug: &'a str,
    pub renderer: &'a dyn DiagramRenderer,
    pub known_hashes: std::collections::HashSet<String>,
    /// Variant URLs per unit-relative image path (decision 20). Missing key
    /// or empty variants ⇒ plain <img> rewrite (gif/svg/unprocessed/degraded).
    pub images: &'a HashMap<String, ImageVariants>,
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

/// Unit-relative path of a local (rewritable) image dest: None for empty,
/// absolute, fragment, URL-qualified, and mailto dests.
fn local_rel(dest: &str) -> Option<&str> {
    if dest.is_empty()
        || dest.contains("://")
        || dest.starts_with('/')
        || dest.starts_with('#')
        || dest.starts_with("mailto:")
    {
        return None;
    }
    Some(dest.strip_prefix("./").unwrap_or(dest))
}

/// Percent-encode the path portion of a URL for attribute emission: RFC 3986
/// unreserved characters and `/` pass through, everything else becomes %XX
/// UTF-8. Applied to the REL only — `asset_base` is config-controlled and
/// must never be encoded (its `:` and host would break).
pub(crate) fn encode_url(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' => {
                out.push(b as char)
            }
            _ => {
                let _ = write!(out, "%{b:02X}");
            }
        }
    }
    out
}

/// Local asset links (images only in B2) → `{asset_base}/c/{kind}/{slug}/{rel}`
/// (decision D18). Absolute, fragment, and URL-qualified dests pass through.
/// The rel is percent-encoded (`encode_url`); `asset_base` never is.
fn rewrite_image_dest(dest: &str, ctx: &RenderCtx<'_>) -> String {
    match local_rel(dest) {
        Some(rel) => format!(
            "{}/c/{}/{}/{}",
            ctx.asset_base,
            ctx.kind,
            ctx.slug,
            encode_url(rel)
        ),
        None => dest.to_string(),
    }
}

/// <picture> markup for a variant-processed image (decision 20): avif
/// source first, webp second, original /c/ URL as the <img> fallback.
fn picture_html(variants: &[VariantInfo], fallback_src: &str, alt: &str, title: &str) -> String {
    let srcset = |fmt: &str| -> String {
        variants
            .iter()
            .filter(|v| v.format == fmt)
            .map(|v| format!("{} {}w", v.url, v.width))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut out = String::from("<picture>");
    for fmt in ["avif", "webp"] {
        let s = srcset(fmt);
        if !s.is_empty() {
            let _ = write!(out, r#"<source type="image/{fmt}" srcset="{s}">"#);
        }
    }
    let title_attr = if title.is_empty() {
        String::new()
    } else {
        format!(r#" title="{}""#, escape_html(title))
    };
    let _ = write!(
        out,
        r#"<img src="{}" alt="{}"{title_attr} sizes="100vw">"#,
        fallback_src,
        escape_html(alt)
    );
    out.push_str("</picture>");
    out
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

/// One mermaid block: hash the source; if the hash is already stored or was
/// already rendered earlier in this document, emit the <img> without calling
/// the renderer (spec §5.1 "only on hash miss" — extended to within-document
/// duplicates, which share one persisted pair); on renderer success keep the
/// SVG to persist; on failure degrade to <pre> and record a warning
/// (spec §5.3 — retried on the next scan).
fn render_diagram(source: &str, ctx: &RenderCtx<'_>, out: &mut Rendered) -> String {
    let hash = sha256_hex(source.as_bytes());
    let seen_in_doc = out.attempted_hashes.iter().any(|h| h == &hash);
    out.attempted_hashes.push(hash.clone());
    if seen_in_doc || ctx.known_hashes.contains(&hash) {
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
    // Buffered <picture> emission (decision 20): when the current image has
    // variants, buffer its alt text and emit the whole element as Html at
    // the image End event. The variants borrow lives as long as ctx.
    let mut pic_on = false;
    let mut pic_alt = String::new();
    let mut pic_title = String::new();
    let mut pic_src = String::new();
    let mut pic_variants: &[VariantInfo] = &[];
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
                let fallback = rewrite_image_dest(&dest_url, ctx);
                if let Some(iv) = local_rel(&dest_url).and_then(|rel| ctx.images.get(rel))
                    && !iv.variants.is_empty()
                {
                    pic_on = true;
                    pic_alt.clear();
                    pic_title = title.to_string();
                    pic_src = fallback;
                    pic_variants = &iv.variants;
                } else {
                    events.push(Event::Start(Tag::Image {
                        link_type,
                        dest_url: fallback.into(),
                        title,
                        id,
                    }));
                }
            }
            Event::Text(t) if pic_on => pic_alt.push_str(&t),
            // Inline HTML inside the alt (e.g. ![<a> & 'b'](...)) is part of
            // the literal alt text — buffer it too, or it would leak as a
            // stray tag ahead of the <picture>.
            Event::InlineHtml(t) if pic_on => pic_alt.push_str(&t),
            Event::SoftBreak | Event::HardBreak if pic_on => pic_alt.push(' '),
            Event::End(TagEnd::Image) if pic_on => {
                pic_on = false;
                events.push(Event::Html(
                    picture_html(pic_variants, &pic_src, &pic_alt, &pic_title).into(),
                ));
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
    use std::collections::{HashMap, HashSet};

    fn empty_ctx<'a>(
        asset_base: &'a str,
        images: &'a HashMap<String, ImageVariants>,
    ) -> RenderCtx<'a> {
        RenderCtx {
            asset_base,
            kind: "blog",
            slug: "hello",
            renderer: &StubRenderer,
            known_hashes: HashSet::new(),
            images,
        }
    }

    fn images_map(hash: &str, widths: &[u32]) -> HashMap<String, ImageVariants> {
        let variants = widths
            .iter()
            .flat_map(|w| {
                [
                    VariantInfo {
                        width: *w,
                        format: "avif".into(),
                        url: format!("/m/blog/hello/{hash}-{w}.avif"),
                    },
                    VariantInfo {
                        width: *w,
                        format: "webp".into(),
                        url: format!("/m/blog/hello/{hash}-{w}.webp"),
                    },
                ]
            })
            .collect();
        let mut m = HashMap::new();
        m.insert(
            "assets/pic.jpg".to_string(),
            ImageVariants {
                hash: hash.into(),
                variants,
            },
        );
        m
    }

    #[test]
    fn picture_emitted_for_variant_image() {
        let images = images_map("abc123", &[480, 960]);
        let ctx2 = RenderCtx {
            asset_base: "",
            kind: "blog",
            slug: "hello",
            renderer: &StubRenderer,
            known_hashes: HashSet::new(),
            images: &images,
        };
        let out = render("![a sunset](./assets/pic.jpg \"dusk\")\n", &ctx2);
        let html = &out.html;
        assert!(html.contains("<picture>"), "html: {html}");
        // avif source first, then webp (best compression first)
        let avif = html
            .find(r#"<source type="image/avif""#)
            .expect("avif source");
        let webp = html
            .find(r#"<source type="image/webp""#)
            .expect("webp source");
        assert!(avif < webp);
        assert!(html.contains(
            r#"srcset="/m/blog/hello/abc123-480.avif 480w, /m/blog/hello/abc123-960.avif 960w""#
        ));
        // fallback <img> keeps the original /c/ URL, alt, title, sizes
        assert!(html.contains(r#"src="/c/blog/hello/assets/pic.jpg""#));
        assert!(html.contains(r#"alt="a sunset""#));
        assert!(html.contains(r#"title="dusk""#));
        assert!(html.contains(r#"sizes="100vw""#));
        assert_snapshot!(out.html);
    }

    #[test]
    fn picture_alt_is_escaped() {
        let images = images_map("h", &[480]);
        let ctx2 = RenderCtx {
            asset_base: "",
            kind: "blog",
            slug: "hello",
            renderer: &StubRenderer,
            known_hashes: HashSet::new(),
            images: &images,
        };
        // Brief erratum: the assertion pins &#39; (single quotes) — the input
        // must use 'b', not "b" (escape_html maps " → &quot;).
        let out = render("![<a> & 'b'](assets/pic.jpg)\n", &ctx2);
        assert!(
            out.html.contains(r#"alt="&lt;a&gt; &amp; &#39;b&#39;""#),
            "html: {}",
            out.html
        );
    }

    #[test]
    fn empty_variants_and_unknown_images_stay_plain_img() {
        let mut images = images_map("h", &[480]);
        images.insert(
            "assets/tiny.png".into(),
            ImageVariants {
                hash: "t".into(),
                variants: vec![],
            },
        );
        let ctx2 = RenderCtx {
            asset_base: "",
            kind: "blog",
            slug: "hello",
            renderer: &StubRenderer,
            known_hashes: HashSet::new(),
            images: &images,
        };
        let out = render("![t](assets/tiny.png) ![g](assets/anim.gif)\n", &ctx2);
        assert!(!out.html.contains("<picture>"), "html: {}", out.html);
        assert!(out.html.contains(r#"src="/c/blog/hello/assets/tiny.png""#));
        assert!(out.html.contains(r#"src="/c/blog/hello/assets/anim.gif""#));
    }

    #[test]
    fn renders_basic_markdown_with_tables() {
        let images = HashMap::new();
        let out = render(
            "# Title\n\n| a | b |\n|---|---|\n| 1 | 2 |\n",
            &empty_ctx("", &images),
        );
        assert!(out.html.contains("<table>"));
        assert_snapshot!(out.html);
    }

    #[test]
    fn rewrites_local_image_links_same_origin() {
        let images = HashMap::new();
        let out = render(
            "![alt](./assets/pic.png \"title\")\n",
            &empty_ctx("", &images),
        );
        assert!(out.html.contains(r#"src="/c/blog/hello/assets/pic.png""#));
        assert_snapshot!(out.html);
    }

    #[test]
    fn rewrites_local_image_links_with_static_origin() {
        let images = HashMap::new();
        let out = render(
            "![alt](assets/pic.png)\n",
            &empty_ctx("http://static.localhost:3000", &images),
        );
        assert!(
            out.html
                .contains(r#"src="http://static.localhost:3000/c/blog/hello/assets/pic.png""#)
        );
    }

    #[test]
    fn leaves_external_and_absolute_links_alone() {
        let images = HashMap::new();
        let out = render(
            "![a](https://x.test/i.png) ![b](/abs/i.png) ![c](#frag)\n[text](./page)\n",
            &empty_ctx("", &images),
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
        let images = HashMap::new();
        let src = "graph TD\n  A --> B\n";
        let out = render(&format!("```mermaid\n{src}```\n"), &empty_ctx("", &images));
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
        let images = HashMap::new();
        let ctx2 = RenderCtx {
            asset_base: "",
            kind: "blog",
            slug: "hello",
            renderer: &renderer,
            known_hashes: [hash.clone()].into(),
            images: &images,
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
        let images = HashMap::new();
        let ctx2 = RenderCtx {
            asset_base: "",
            kind: "blog",
            slug: "s",
            renderer: &renderer,
            known_hashes: Default::default(),
            images: &images,
        };
        let out = render("```mermaid\ngraph TD\n  A --> B\n```\n", &ctx2);
        assert!(out.html.contains("<pre>"), "html: {}", out.html);
        assert!(out.html.contains("A --&gt; B"), "source is escaped");
        assert!(!out.html.contains("<img"));
        assert_eq!(out.diagrams.len(), 0);
        assert_eq!(out.attempted_hashes.len(), 1, "failed hash kept for retry");
        assert_eq!(out.warnings.len(), 1);
    }

    #[test]
    fn duplicate_mermaid_blocks_render_once_per_document() {
        let calls = std::sync::atomic::AtomicUsize::new(0);
        let renderer = crate::kroki::test_helpers::FnRenderer(|src| {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(format!("<svg>{src}</svg>"))
        });
        let empty_images: HashMap<String, ImageVariants> = HashMap::new();
        let ctx = RenderCtx {
            asset_base: "",
            kind: "blog",
            slug: "hello",
            renderer: &renderer,
            known_hashes: Default::default(),
            images: &empty_images,
        };
        let body = "```mermaid\ngraph TD\n  A --> B\n```\n\ntext\n\n```mermaid\ngraph TD\n  A --> B\n```\n";
        let out = render(body, &ctx);
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "second identical block must not re-render"
        );
        assert_eq!(out.diagrams.len(), 1, "one persisted pair");
        assert_eq!(
            out.html.matches("<img").count(),
            2,
            "both occurrences emit their img tag"
        );
    }

    #[test]
    fn empty_image_dest_passes_through() {
        let empty_images: HashMap<String, ImageVariants> = HashMap::new();
        let ctx = RenderCtx {
            asset_base: "",
            kind: "blog",
            slug: "hello",
            renderer: &StubRenderer,
            known_hashes: Default::default(),
            images: &empty_images,
        };
        let out = render("![alt]()", &ctx);
        assert!(
            out.html.contains(r#"src="""#),
            "empty dest is not rewritten: {}",
            out.html
        );
        assert!(
            !out.html.contains("/c/"),
            "no trailing-slash /c/ URL: {}",
            out.html
        );
    }

    #[test]
    fn encode_url_percent_encodes_only_the_unsafe() {
        assert_eq!(
            encode_url("assets/my pic & co.png"),
            "assets/my%20pic%20%26%20co.png"
        );
        assert_eq!(
            encode_url("blog/hello/h1-480.webp"),
            "blog/hello/h1-480.webp"
        );
        assert_eq!(
            encode_url("pic%20already.png"),
            "pic%2520already.png",
            "% itself is encoded — no double decoding"
        );
        assert_eq!(
            encode_url("crème.png"),
            "cr%C3%A8me.png",
            "UTF-8 bytes, uppercase hex"
        );
    }

    #[test]
    fn plain_img_paths_are_percent_encoded() {
        let empty_images: HashMap<String, ImageVariants> = HashMap::new();
        let ctx = RenderCtx {
            asset_base: "",
            kind: "blog",
            slug: "hello",
            renderer: &StubRenderer,
            known_hashes: Default::default(),
            images: &empty_images,
        };
        // Angle-bracket form: a bare CommonMark dest cannot contain spaces, so
        // this is the only way an author writes a space-bearing path.
        let out = render("![alt](<assets/my pic & co.png>)", &ctx);
        assert!(
            out.html
                .contains(r#"src="/c/blog/hello/assets/my%20pic%20%26%20co.png""#),
            "plain path encoded: {}",
            out.html
        );
    }

    #[test]
    fn picture_fallback_and_variant_urls_stay_parseable() {
        // variant URLs arrive pre-encoded at construction (reconcile encodes the
        // tool relpath); the fallback arrives pre-encoded via rewrite_image_dest.
        let variants = vec![VariantInfo {
            width: 480,
            format: "webp".into(),
            url: "/m/blog/hello/h1-480.webp".into(),
        }];
        let mut images = HashMap::new();
        images.insert(
            "assets/pic 2.png".to_string(),
            ImageVariants {
                hash: "h1".into(),
                variants,
            },
        );
        let ctx = RenderCtx {
            asset_base: "",
            kind: "blog",
            slug: "hello",
            renderer: &StubRenderer,
            known_hashes: Default::default(),
            images: &images,
        };
        let out = render("![alt](<assets/pic 2.png>)", &ctx);
        assert!(
            out.html
                .contains(r#"srcset="/m/blog/hello/h1-480.webp 480w""#),
            "variant url: {}",
            out.html
        );
        assert!(
            out.html
                .contains(r#"src="/c/blog/hello/assets/pic%202.png""#),
            "fallback encoded (space became %20): {}",
            out.html
        );
    }
}
