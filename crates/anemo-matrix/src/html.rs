//! The HTML of a formatted Matrix message as [`Rich`] text.
//!
//! Only what the Matrix spec suggests clients send is kept: paragraphs,
//! headings, quotes, lists, code, bold, italic, strike-through, links and
//! custom emoji. Anything else shows as its text. The reply fallback (`<mx-reply>`) is
//! dropped, as replies show their original separately.

use anemo_core::markup::{Block, BlockKind, Rich, Span, Style};
use ruma_html::{Html, NodeData, NodeRef};

/// Escapes text for HTML, as the Markdown renderer does.
pub fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// The text of escaped HTML.
pub fn unescape(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
}

/// `html` as rich text, or `None` when it has no text at all.
pub fn rich(html: &str) -> Option<Rich> {
    let html = Html::parse(html);
    let mut builder = Builder::default();
    for node in html.children() {
        builder.node(&node);
    }
    builder.flush();
    let mut blocks = builder.blocks;
    for block in &mut blocks {
        block.find_links();
    }
    (!blocks.is_empty()).then_some(Rich { blocks })
}

#[derive(Default)]
struct Builder {
    blocks: Vec<Block>,
    text: String,
    spans: Vec<Span>,
    /// Inline styles open now, and where in `text` they started.
    open: Vec<(Style, usize)>,
    /// Block kinds open now, innermost last.
    kinds: Vec<BlockKind>,
    /// Inside `<pre>`: whitespace counts.
    pre: usize,
    /// The numbering of each list open now: `None` for bullets.
    lists: Vec<Option<u32>>,
}

impl Builder {
    fn kind(&self) -> BlockKind {
        if self.pre > 0 {
            return BlockKind::Code;
        }
        self.kinds.last().copied().unwrap_or(BlockKind::Paragraph)
    }

    /// Ends the block being written, carrying open styles into the next.
    fn flush(&mut self) {
        let trimmed = if self.pre > 0 {
            self.text.trim_end_matches('\n').len()
        } else {
            self.text.trim_end().len()
        };
        self.text.truncate(trimmed);
        for (style, start) in &mut self.open {
            if *start < self.text.len() {
                self.spans.push(Span {
                    range: *start..self.text.len(),
                    style: style.clone(),
                });
            }
            *start = 0;
        }
        if !self.text.is_empty() {
            let kind = self.kind();
            let mut spans = std::mem::take(&mut self.spans);
            spans.retain(|s| s.range.end <= self.text.len() && !s.range.is_empty());
            spans.sort_by_key(|s| (s.range.start, s.range.end));
            // Paragraphs in a row of the same kind read as one block with
            // a blank line between, so a quote of two paragraphs keeps one
            // bar beside it.
            match self.blocks.last_mut() {
                Some(last) if last.kind == kind && kind != BlockKind::Code => {
                    let shift = last.text.len() + 2;
                    last.text.push_str("\n\n");
                    last.text.push_str(&self.text);
                    last.spans.extend(spans.into_iter().map(|mut s| {
                        s.range = s.range.start + shift..s.range.end + shift;
                        s
                    }));
                }
                _ => self.blocks.push(Block {
                    kind,
                    text: std::mem::take(&mut self.text),
                    spans,
                }),
            }
        }
        self.text.clear();
        self.spans.clear();
    }

    fn push_text(&mut self, text: &str) {
        if self.pre > 0 {
            self.text.push_str(text);
            return;
        }
        for c in text.chars() {
            if c.is_whitespace() {
                if !self.text.is_empty() && !self.text.ends_with([' ', '\n']) {
                    self.text.push(' ');
                }
            } else {
                self.text.push(c);
            }
        }
    }

    fn line_break(&mut self) {
        while self.text.ends_with(' ') {
            self.text.pop();
        }
        self.text.push('\n');
    }

    fn block(&mut self, kind: Option<BlockKind>, children: impl FnOnce(&mut Self)) {
        self.flush();
        if let Some(kind) = kind {
            self.kinds.push(kind);
        }
        children(self);
        self.flush();
        if kind.is_some() {
            self.kinds.pop();
        }
    }

    fn inline(&mut self, style: Style, children: impl FnOnce(&mut Self)) {
        self.open.push((style, self.text.len()));
        children(self);
        if let Some((style, start)) = self.open.pop()
            && start < self.text.len()
        {
            self.spans.push(Span {
                range: start..self.text.len(),
                style,
            });
        }
    }

    fn children(&mut self, node: &NodeRef) {
        for child in node.children() {
            self.node(&child);
        }
    }

    fn node(&mut self, node: &NodeRef) {
        let element = match node.data() {
            NodeData::Text(text) => {
                let text = text.borrow().to_string();
                self.push_text(&text);
                return;
            }
            NodeData::Element(element) => element,
            NodeData::Document => {
                self.children(node);
                return;
            }
            NodeData::Other => return,
        };
        let name = element.name.local.to_string();
        let attr = |key: &str| {
            element
                .attrs
                .borrow()
                .iter()
                .find(|a| &*a.name.local == key)
                .map(|a| a.value.to_string())
        };
        match name.as_str() {
            "mx-reply" | "script" | "style" | "head" => {}
            "br" => self.line_break(),
            "p" | "div" | "table" | "tr" | "hr" => self.block(None, |b| b.children(node)),
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                self.block(Some(BlockKind::Heading), |b| b.children(node))
            }
            "blockquote" => self.block(Some(BlockKind::Quote), |b| b.children(node)),
            "pre" => {
                self.flush();
                self.pre += 1;
                self.children(node);
                self.flush();
                self.pre -= 1;
            }
            "ul" | "ol" => {
                let start = attr("start").and_then(|s| s.parse().ok()).unwrap_or(1);
                self.lists.push((name == "ol").then_some(start));
                self.block(None, |b| b.children(node));
                self.lists.pop();
            }
            "li" => {
                // Each item starts its own line in the list's block.
                if !self.text.is_empty() {
                    self.line_break();
                }
                let depth = self.lists.len().saturating_sub(1);
                self.text.push_str(&"    ".repeat(depth));
                let marker = match self.lists.last_mut() {
                    Some(Some(n)) => {
                        let marker = format!("{n}. ");
                        *n += 1;
                        marker
                    }
                    _ => "• ".to_owned(),
                };
                self.text.push_str(&marker);
                self.children(node);
            }
            "b" | "strong" => self.inline(Style::Bold, |b| b.children(node)),
            "i" | "em" => self.inline(Style::Italic, |b| b.children(node)),
            "del" | "s" | "strike" => self.inline(Style::Strike, |b| b.children(node)),
            "code" if self.pre == 0 => self.inline(Style::Code, |b| b.children(node)),
            "a" => match attr("href").filter(|h| is_web_link(h)) {
                Some(href) => self.inline(Style::Link(href), |b| b.children(node)),
                None => self.children(node),
            },
            "img" => {
                let Some(alt) = attr("alt").or_else(|| attr("title")) else {
                    return;
                };
                // A custom emoji shows as its picture where it can, else as
                // its text.
                match attr("src").filter(|src| src.starts_with("mxc://")) {
                    Some(src) if attr("data-mx-emoticon").is_some() => {
                        self.inline(Style::Emoticon(src), |b| b.push_text(&alt))
                    }
                    _ => self.push_text(&alt),
                }
            }
            _ => self.children(node),
        }
    }
}

/// Links that open in the browser; others, such as `javascript:`, show as
/// text.
fn is_web_link(href: &str) -> bool {
    let lower = href.to_ascii_lowercase();
    ["https://", "http://", "mailto:"]
        .iter()
        .any(|scheme| lower.starts_with(scheme))
}

#[cfg(test)]
mod tests {
    use super::*;

    type Summary = Vec<(BlockKind, String, Vec<(String, Style)>)>;

    fn summary(rich: &Rich) -> Summary {
        rich.blocks
            .iter()
            .map(|b| {
                (
                    b.kind,
                    b.text.clone(),
                    b.spans
                        .iter()
                        .map(|s| (b.text[s.range.clone()].to_owned(), s.style.clone()))
                        .collect(),
                )
            })
            .collect()
    }

    #[test]
    fn custom_emoji_keep_their_picture_and_text() {
        let rich = rich(
            "Hi <img data-mx-emoticon src=\"mxc://example.org/blob\" alt=\":blob:\" height=\"32\"> \
             <img src=\"mxc://example.org/photo\" alt=\"a photo\">",
        )
        .unwrap();
        assert_eq!(
            summary(&rich),
            vec![(
                BlockKind::Paragraph,
                "Hi :blob: a photo".to_owned(),
                vec![(
                    ":blob:".to_owned(),
                    Style::Emoticon("mxc://example.org/blob".into())
                )]
            )]
        );
        let alone =
            super::rich("<img data-mx-emoticon src=\"mxc://example.org/blob\" alt=\":blob:\">")
                .unwrap();
        assert_eq!(
            alone.only_emoticons(),
            Some(vec![("mxc://example.org/blob", ":blob:")])
        );
    }

    #[test]
    fn inline_styles_and_links() {
        let rich = rich(
            "Hello <b>bold <i>both</i></b> and <a href=\"https://example.org\">a link</a> \
             <code>x &lt; y</code>",
        )
        .unwrap();
        assert_eq!(
            summary(&rich),
            vec![(
                BlockKind::Paragraph,
                "Hello bold both and a link x < y".to_owned(),
                vec![
                    ("bold both".to_owned(), Style::Bold),
                    ("both".to_owned(), Style::Italic),
                    (
                        "a link".to_owned(),
                        Style::Link("https://example.org".into())
                    ),
                    ("x < y".to_owned(), Style::Code),
                ]
            )]
        );
    }

    #[test]
    fn blocks_quotes_code_and_lists() {
        let rich = rich(
            "<mx-reply><blockquote>old</blockquote></mx-reply>\
             <p>First</p>\n<blockquote>\n<p>Quoted</p>\n</blockquote>\n\
             <pre><code>fn main() {\n    run();\n}\n</code></pre>\n\
             <ul>\n<li>one</li>\n<li>two</li>\n</ul>\n<ol start=\"3\"><li>three</li></ol>",
        )
        .unwrap();
        let kinds: Vec<_> = summary(&rich)
            .into_iter()
            .map(|(kind, text, _)| (kind, text))
            .collect();
        assert_eq!(
            kinds,
            vec![
                (BlockKind::Paragraph, "First".to_owned()),
                (BlockKind::Quote, "Quoted".to_owned()),
                (BlockKind::Code, "fn main() {\n    run();\n}".to_owned()),
                (BlockKind::Paragraph, "• one\n• two\n\n3. three".to_owned()),
            ]
        );
    }

    #[test]
    fn unsafe_links_are_text() {
        let rich = rich("<a href=\"javascript:alert(1)\">click</a>").unwrap();
        assert!(rich.blocks[0].spans.is_empty());
    }

    #[test]
    fn bare_links_in_html_are_found() {
        let rich = rich("<p>see https://example.org</p>").unwrap();
        assert_eq!(
            rich.blocks[0].spans[0].style,
            Style::Link("https://example.org".into())
        );
    }
}
