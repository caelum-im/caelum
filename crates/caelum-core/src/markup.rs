// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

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
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Rich {
    pub blocks: Vec<Block>,
}

/// A paragraph, quote, code block or heading.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Block {
    pub kind: BlockKind,
    pub text: String,
    /// Styled ranges of `text`, by byte offset. They may nest and overlap.
    pub spans: Vec<Span>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum BlockKind {
    Paragraph,
    Quote,
    Code,
    Heading,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Span {
    pub range: Range<usize>,
    pub style: Style,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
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
    /// Hidden until the reader asks to see it.
    Spoiler,
}

/// What stands for hidden text where it cannot be revealed: room lists,
/// quotes and notifications.
pub const HIDDEN: &str = "[spoiler]";

/// The mark around hidden text in what people write: `||like this||`.
pub const SPOILER_MARK: &str = "||";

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

impl Block {
    /// The hidden ranges of the text, in order and apart from each other.
    pub fn spoilers(&self) -> Vec<Range<usize>> {
        let mut ranges: Vec<Range<usize>> = self
            .spans
            .iter()
            .filter(|s| s.style == Style::Spoiler && !s.range.is_empty())
            .filter(|s| self.text.get(s.range.clone()).is_some())
            .map(|s| s.range.clone())
            .collect();
        ranges.sort_by_key(|r| r.start);
        ranges.dedup_by(|later, kept| {
            let joins = later.start <= kept.end;
            if joins {
                kept.end = kept.end.max(later.end);
            }
            joins
        });
        ranges
    }

    fn with_hidden_spoilers(&self) -> Self {
        let spoilers = self.spoilers();
        if spoilers.is_empty() {
            return self.clone();
        }
        let mut text = String::new();
        let mut spans = Vec::new();
        // Where each byte offset outside the hidden ranges ends up.
        let mut shifts: Vec<(usize, isize)> = vec![(0, 0)];
        let mut at = 0;
        for range in &spoilers {
            text.push_str(&self.text[at..range.start]);
            let start = text.len();
            text.extend(
                self.text[range.clone()]
                    .chars()
                    .map(|c| if c.is_whitespace() { c } else { '•' }),
            );
            spans.push(Span {
                range: start..text.len(),
                style: Style::Spoiler,
            });
            shifts.push((range.end, text.len() as isize - range.end as isize));
            at = range.end;
        }
        text.push_str(&self.text[at..]);
        let moved = |offset: usize| {
            let (_, shift) = shifts
                .iter()
                .rev()
                .find(|(from, _)| *from <= offset)
                .expect("starts at 0");
            offset.saturating_add_signed(*shift)
        };
        for span in self.spans.iter().filter(|s| s.style != Style::Spoiler) {
            // The parts of the span outside every hidden range.
            let mut start = span.range.start;
            for hidden in &spoilers {
                if hidden.end <= start || hidden.start >= span.range.end {
                    continue;
                }
                if start < hidden.start {
                    spans.push(Span {
                        range: moved(start)..moved(start) + (hidden.start - start),
                        style: span.style.clone(),
                    });
                }
                start = hidden.end;
            }
            if start < span.range.end {
                spans.push(Span {
                    range: moved(start)..moved(start) + (span.range.end - start),
                    style: span.style.clone(),
                });
            }
        }
        spans.sort_by_key(|s| (s.range.start, s.range.end));
        Self {
            kind: self.kind,
            text,
            spans,
        }
    }
}

/// Splits what someone wrote into what is said openly and what is hidden,
/// where a message can only be hidden as a whole (XEP-0382): `about the
/// end: ||they win||`. `None` when nothing in it is marked as hidden. With
/// text after the hidden part, all of it is hidden, so that nothing marked
/// is ever sent openly.
pub fn split_spoiler(text: &str) -> Option<(String, String)> {
    let found = marked_spoilers(text);
    let first = found.first()?;
    let last = found.last()?;
    let mark = SPOILER_MARK.len();
    if found.len() == 1 && text[last.end..].trim().is_empty() {
        return Some((
            text[..first.start].trim().to_owned(),
            text[first.start + mark..first.end - mark].trim().to_owned(),
        ));
    }
    let mut open = String::new();
    let mut at = 0;
    for range in &found {
        open.push_str(&text[at..range.start]);
        open.push_str(&text[range.start + mark..range.end - mark]);
        at = range.end;
    }
    open.push_str(&text[at..]);
    Some((String::new(), open.trim().to_owned()))
}

/// The ranges of `text` marked as hidden, marks included. As with message
/// styling, there is no space just inside the marks, so that `a || b || c`
/// stays as it is.
pub fn marked_spoilers(text: &str) -> Vec<Range<usize>> {
    let mark = SPOILER_MARK.len();
    let mut found = Vec::new();
    let mut at = 0;
    while let Some(start) = text[at..].find(SPOILER_MARK).map(|i| at + i) {
        let inside = start + mark;
        let opens = text[inside..]
            .chars()
            .next()
            .is_some_and(|c| !c.is_whitespace() && c != '|');
        let close = opens.then(|| {
            text[inside..]
                .match_indices(SPOILER_MARK)
                .map(|(i, _)| inside + i)
                .find(|&end| {
                    text[inside..end]
                        .chars()
                        .next_back()
                        .is_some_and(|c| !c.is_whitespace())
                })
        });
        match close.flatten() {
            Some(end) => {
                found.push(start..end + mark);
                at = end + mark;
            }
            None => at = inside,
        }
    }
    found
}

impl Rich {
    /// The custom emoji of a message that holds nothing else, as their
    /// picture's key and their text, in order; `None` for any other
    /// message, and for hidden ones.
    pub fn only_emoticons(&self) -> Option<Vec<(&str, &str)>> {
        if self.has_spoilers() {
            return None;
        }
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

    /// Whether any of the text is hidden until asked for.
    pub fn has_spoilers(&self) -> bool {
        self.blocks.iter().any(|block| !block.spoilers().is_empty())
    }

    /// `secret` hidden as a whole, styled as XEP-0393 says, under the
    /// `hint` of what it is about, if there is one (XEP-0382).
    pub fn spoiler(hint: &str, secret: &str) -> Self {
        let mut rich = Self::styled(secret);
        for block in &mut rich.blocks {
            block.spans.insert(
                0,
                Span {
                    range: 0..block.text.len(),
                    style: Style::Spoiler,
                },
            );
        }
        if !hint.trim().is_empty() {
            rich.blocks
                .insert(0, Block::new(BlockKind::Paragraph, hint.trim()));
        }
        rich
    }

    /// The text with each hidden part written as `replace` says.
    fn replace_spoilers(&self, replace: impl Fn(&str) -> String) -> String {
        let blocks: Vec<String> = self
            .blocks
            .iter()
            .map(|block| {
                let mut out = String::new();
                let mut at = 0;
                for range in block.spoilers() {
                    out.push_str(&block.text[at..range.start]);
                    out.push_str(&replace(&block.text[range.clone()]));
                    at = range.end;
                }
                out.push_str(&block.text[at..]);
                out
            })
            .collect();
        blocks.join("\n")
    }

    /// The text for places that cannot reveal its hidden parts.
    pub fn masked_text(&self) -> String {
        self.replace_spoilers(|_| HIDDEN.to_owned())
    }

    /// The text with its hidden parts marked as people write them.
    pub fn marked_text(&self) -> String {
        self.replace_spoilers(|secret| format!("{SPOILER_MARK}{secret}{SPOILER_MARK}"))
    }

    /// The text to show while its hidden parts stay hidden: dots stand for
    /// their characters, so neither selecting nor reading it out gives them
    /// away, and what is styled inside them is dropped.
    pub fn with_hidden_spoilers(&self) -> Self {
        Self {
            blocks: self
                .blocks
                .iter()
                .map(Block::with_hidden_spoilers)
                .collect(),
        }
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
    fn hidden_text_is_marked_in_pairs_without_inner_spaces() {
        let marked = |text: &str| -> Vec<String> {
            marked_spoilers(text)
                .into_iter()
                .map(|r| text[r].to_owned())
                .collect()
        };
        assert_eq!(marked("a ||b c|| d ||e||"), ["||b c||", "||e||"]);
        for text in ["a || b || c", "||", "||||", "||open", "|| no||"] {
            assert!(marked(text).is_empty(), "{text}");
        }
    }

    #[test]
    fn a_message_hidden_as_a_whole_keeps_a_hint_only_before_it() {
        let split = |text| split_spoiler(text);
        assert_eq!(
            split("The end: ||they *win*||"),
            Some(("The end:".into(), "they *win*".into()))
        );
        assert_eq!(split("||all||"), Some((String::new(), "all".into())));
        // Text after it would be lost from the hint: hide everything.
        assert_eq!(
            split("so ||they win|| and go ||home||"),
            Some((String::new(), "so they win and go home".into()))
        );
        assert_eq!(split("a || b || c"), None);
    }

    #[test]
    fn hidden_text_does_not_show_until_asked_for() {
        let mut block = Block::new(BlockKind::Paragraph, "it was https://e.org/é here ok");
        let secret = "https://e.org/é here";
        let start = block.text.find(secret).unwrap();
        block.spans.push(Span {
            range: start..start + secret.len(),
            style: Style::Spoiler,
        });
        block.spans.push(Span {
            range: 3..block.text.len(),
            style: Style::Bold,
        });
        block.find_links();
        let rich = Rich {
            blocks: vec![block],
        };
        assert!(rich.has_spoilers());
        assert_eq!(rich.masked_text(), "it was [spoiler] ok");
        assert_eq!(rich.marked_text(), format!("it was ||{secret}|| ok"));
        let hidden = rich.with_hidden_spoilers();
        assert_eq!(hidden.blocks[0].text, "it was ••••••••••••••• •••• ok");
        assert_eq!(
            spans(&hidden),
            vec![
                ("was ", Style::Bold),
                ("••••••••••••••• ••••", Style::Spoiler),
                (" ok", Style::Bold),
            ]
        );
    }

    #[test]
    fn spoilers_hide_every_block_but_the_hint() {
        let rich = Rich::spoiler("the end", "> he said\nyes");
        assert_eq!(rich.blocks.len(), 3);
        assert_eq!(rich.masked_text(), "the end\n[spoiler]\n[spoiler]");
        assert!(!Rich::spoiler("", "x").blocks[0].spoilers().is_empty());
        assert!(!Rich::styled("||x||").has_spoilers());
    }

    #[test]
    fn spans_do_not_cross_lines() {
        assert!(Rich::styled("*one\ntwo*").is_plain());
    }
}
