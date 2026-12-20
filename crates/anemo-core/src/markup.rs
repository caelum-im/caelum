//! Formatted message text: paragraphs, quotes and code blocks, with bold,
//! italic, struck-through, code and link ranges inside them.
//!
//! Matrix sends formatting as HTML, which its backend turns into [`Rich`];
//! XMPP marks it up in the text itself ([XEP-0393] message styling), which
//! [`Rich::styled`] reads.
//!
//! [XEP-0393]: https://xmpp.org/extensions/xep-0393.html

use std::ops::Range;

/// A message's text as blocks to show one under another.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Rich {
    pub blocks: Vec<Block>,
}

/// A paragraph, quote, code block or heading.
#[derive(Clone, Debug, PartialEq)]
pub struct Block {
    pub kind: BlockKind,
    pub text: String,
    /// Styled ranges of `text`, by byte offset. They may nest and overlap.
    pub spans: Vec<Span>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockKind {
    Paragraph,
    Quote,
    Code,
    Heading,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Span {
    pub range: Range<usize>,
    pub style: Style,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Style {
    Bold,
    Italic,
    Strike,
    Code,
    /// A link to this address.
    Link(String),
    /// A custom emoji: the picture by this key, which the text (its
    /// `:shortcode:`) stands for.
    Emoticon(String),
}

impl Block {
    pub fn new(kind: BlockKind, text: impl Into<String>) -> Self {
        Self {
            kind,
            text: text.into(),
            spans: Vec::new(),
        }
    }

    /// Marks the web links written in the text that no span links yet.
    pub fn find_links(&mut self) {
        if self.kind == BlockKind::Code {
            return;
        }
        for range in crate::links::all_links(&self.text) {
            let linked = self.spans.iter().any(|s| {
                matches!(s.style, Style::Link(_) | Style::Code)
                    && s.range.start < range.end
                    && range.start < s.range.end
            });
            if !linked {
                let url = self.text[range.clone()].to_owned();
                self.spans.push(Span {
                    range,
                    style: Style::Link(url),
                });
            }
        }
        self.spans.sort_by_key(|s| (s.range.start, s.range.end));
    }
}

impl Rich {
    /// The custom emoji of a message that holds nothing else, as their
    /// picture's key and their text, in order; `None` for any other
    /// message.
    pub fn only_emoticons(&self) -> Option<Vec<(&str, &str)>> {
        let [block] = self.blocks.as_slice() else {
            return None;
        };
        if block.kind != BlockKind::Paragraph {
            return None;
        }
        let mut emoticons: Vec<_> = block
            .spans
            .iter()
            .filter_map(|span| match &span.style {
                Style::Emoticon(key) => Some((span.range.clone(), key.as_str())),
                _ => None,
            })
            .collect();
        emoticons.sort_by_key(|(range, _)| range.start);
        let mut at = 0;
        let mut found = Vec::new();
        for (range, key) in emoticons {
            let text = block.text.get(range.clone())?;
            if range.start < at || !block.text[at..range.start].trim().is_empty() {
                return None;
            }
            found.push((key, text));
            at = range.end;
        }
        (!found.is_empty() && block.text[at..].trim().is_empty()).then_some(found)
    }

    /// The keys of the custom emoji pictures in the text.
    pub fn emoticon_keys(&self) -> impl Iterator<Item = &String> {
        self.blocks
            .iter()
            .flat_map(|block| &block.spans)
            .filter_map(|span| match &span.style {
                Style::Emoticon(key) => Some(key),
                _ => None,
            })
    }

    /// Text without formatting, with its links marked.
    pub fn plain(text: &str) -> Self {
        let mut block = Block::new(BlockKind::Paragraph, text);
        block.find_links();
        Self {
            blocks: vec![block],
        }
    }

    /// Text styled as XEP-0393 says: `*bold*`, `_italic_`, `~struck~`,
    /// `` `code` ``, lines starting with `>` quoted and lines between
    /// ` ``` ` fences preformatted. The styling characters stay in the text,
    /// as the XEP asks, so what shows is what was written.
    pub fn styled(text: &str) -> Self {
        let mut blocks: Vec<Block> = Vec::new();
        let mut lines = text.split('\n').peekable();
        let push_line =
            |blocks: &mut Vec<Block>, kind: BlockKind, line: &str| match blocks.last_mut() {
                Some(block) if block.kind == kind && kind != BlockKind::Code => {
                    block.text.push('\n');
                    block.text.push_str(line);
                }
                _ => blocks.push(Block::new(kind, line)),
            };
        while let Some(line) = lines.next() {
            if line.starts_with("```") {
                // Preformatted to the closing fence, or to the end.
                let mut code = Vec::new();
                for inner in lines.by_ref() {
                    if inner == "```" {
                        break;
                    }
                    code.push(inner);
                }
                blocks.push(Block::new(BlockKind::Code, code.join("\n")));
            } else if let Some(quoted) = line.strip_prefix('>') {
                let quoted = quoted.trim_start_matches('>');
                let quoted = quoted.strip_prefix(' ').unwrap_or(quoted);
                push_line(&mut blocks, BlockKind::Quote, quoted);
            } else {
                push_line(&mut blocks, BlockKind::Paragraph, line);
            }
        }
        for block in &mut blocks {
            if block.kind != BlockKind::Code {
                let mut spans = Vec::new();
                let mut at = 0;
                for line in block.text.split('\n') {
                    styled_spans(line, at, &mut spans);
                    at += line.len() + 1;
                }
                block.spans = spans;
                block.find_links();
            }
        }
        if blocks.is_empty() {
            blocks.push(Block::new(BlockKind::Paragraph, ""));
        }
        Self { blocks }
    }

    /// Whether this is one paragraph with nothing styled in it.
    pub fn is_plain(&self) -> bool {
        matches!(self.blocks.as_slice(), [b] if b.kind == BlockKind::Paragraph && b.spans.is_empty())
    }
}

/// XEP-0393 spans in one line, whose first byte is at `base`.
fn styled_spans(line: &str, base: usize, out: &mut Vec<Span>) {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        let style = match c {
            b'*' => Style::Bold,
            b'_' => Style::Italic,
            b'~' => Style::Strike,
            b'`' => Style::Code,
            _ => {
                i += 1;
                continue;
            }
        };
        // An opening directive starts the line or follows a space, and is
        // followed by text.
        let opens = (i == 0 || bytes[i - 1].is_ascii_whitespace())
            && bytes
                .get(i + 1)
                .is_some_and(|&n| !n.is_ascii_whitespace() && n != c);
        if !opens {
            i += 1;
            continue;
        }
        // The first matching directive after text that is not a space
        // closes it.
        let close =
            (i + 2..bytes.len()).find(|&j| bytes[j] == c && !bytes[j - 1].is_ascii_whitespace());
        let Some(j) = close else {
            i += 1;
            continue;
        };
        out.push(Span {
            range: base + i + 1..base + j,
            style: style.clone(),
        });
        if style != Style::Code {
            styled_spans(&line[i + 1..j], base + i + 1, out);
        }
        i = j + 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `text` with the emoticons named in it, each by its text.
    fn with_emoticons(text: &str, emoticons: &[&str]) -> Rich {
        let mut block = Block::new(BlockKind::Paragraph, text);
        for name in emoticons {
            let start = text.find(name).unwrap();
            block.spans.push(Span {
                range: start..start + name.len(),
                style: Style::Emoticon(format!("mxc://example.org/{}", name.trim_matches(':'))),
            });
        }
        Rich {
            blocks: vec![block],
        }
    }

    #[test]
    fn messages_of_custom_emoji_alone_are_told_apart() {
        let rich = with_emoticons(" :blob: :cat:", &[":cat:", ":blob:"]);
        assert_eq!(
            rich.only_emoticons(),
            Some(vec![
                ("mxc://example.org/blob", ":blob:"),
                ("mxc://example.org/cat", ":cat:")
            ])
        );
        assert_eq!(rich.emoticon_keys().count(), 2);
        assert_eq!(
            with_emoticons("hi :blob:", &[":blob:"]).only_emoticons(),
            None
        );
        assert_eq!(
            with_emoticons(":blob: hi", &[":blob:"]).only_emoticons(),
            None
        );
        assert_eq!(Rich::plain("just text").only_emoticons(), None);
        let mut quoted = with_emoticons(":blob:", &[":blob:"]);
        quoted.blocks[0].kind = BlockKind::Quote;
        assert_eq!(quoted.only_emoticons(), None);
    }

    fn spans(rich: &Rich) -> Vec<(&str, Style)> {
        let block = &rich.blocks[0];
        block
            .spans
            .iter()
            .map(|s| (&block.text[s.range.clone()], s.style.clone()))
            .collect()
    }

    #[test]
    fn plain_text_marks_links() {
        let rich = Rich::plain("see https://example.org/a, then");
        assert_eq!(
            spans(&rich),
            vec![(
                "https://example.org/a",
                Style::Link("https://example.org/a".into())
            )]
        );
    }

    #[test]
    fn styling_finds_spans_and_keeps_the_directives() {
        let rich = Rich::styled("a *bold _both_* and `co*de*` ~gone~");
        assert_eq!(rich.blocks[0].text, "a *bold _both_* and `co*de*` ~gone~");
        assert_eq!(
            spans(&rich),
            vec![
                ("bold _both_", Style::Bold),
                ("both", Style::Italic),
                ("co*de*", Style::Code),
                ("gone", Style::Strike),
            ]
        );
    }

    #[test]
    fn styling_needs_text_against_the_directives() {
        for text in ["2 * 3 * 4", "**", "snake_case_name", "* list item"] {
            assert!(Rich::styled(text).is_plain(), "{text}");
        }
    }

    #[test]
    fn styling_reads_quotes_and_code_blocks() {
        let rich = Rich::styled("> quoted\n> more\nplain\n```\nlet *x* = 1;\n```\nafter");
        let kinds: Vec<_> = rich
            .blocks
            .iter()
            .map(|b| (b.kind, b.text.as_str()))
            .collect();
        assert_eq!(
            kinds,
            vec![
                (BlockKind::Quote, "quoted\nmore"),
                (BlockKind::Paragraph, "plain"),
                (BlockKind::Code, "let *x* = 1;"),
                (BlockKind::Paragraph, "after"),
            ]
        );
        assert!(rich.blocks[2].spans.is_empty());
    }

    #[test]
    fn spans_do_not_cross_lines() {
        assert!(Rich::styled("*one\ntwo*").is_plain());
    }
}
