// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Links in messages, and what the pages they point at say about
//! themselves (Open Graph and the like), for link previews.

/// The first web link in `text`, without punctuation that ends the
/// sentence around it.
pub fn first_link(text: &str) -> Option<&str> {
    text.split(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"' | '“' | '”'))
        .find_map(|word| {
            let start = word.find("https://").or_else(|| word.find("http://"))?;
            // A link inside a word, such as "xhttps://", is not one.
            if word[..start]
                .chars()
                .next_back()
                .is_some_and(char::is_alphanumeric)
            {
                return None;
            }
            let link = trim_link(&word[start..]);
            let host = link.split_once("://")?.1;
            (!host.is_empty() && !host.starts_with('/')).then_some(link)
        })
}

/// Where each web link in `text` is, as byte ranges, by the rules of
/// [`first_link`].
pub fn all_links(text: &str) -> Vec<std::ops::Range<usize>> {
    let mut found = Vec::new();
    let mut word_start = None;
    let is_break = |c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"' | '“' | '”');
    for (i, c) in text.char_indices().chain([(text.len(), ' ')]) {
        match (is_break(c), word_start) {
            (true, Some(start)) => {
                word_start = None;
                let word = &text[start..i];
                if let Some(link) = first_link(word) {
                    // `first_link` returns a slice of `word`.
                    let at = start + (link.as_ptr() as usize - word.as_ptr() as usize);
                    found.push(at..at + link.len());
                }
            }
            (false, None) => word_start = Some(i),
            _ => {}
        }
    }
    found
}

/// `link` without the punctuation after it, keeping a closing bracket that
/// belongs to it, as in `https://en.wikipedia.org/wiki/Rust_(language)`.
fn trim_link(mut link: &str) -> &str {
    loop {
        let Some(last) = link.chars().next_back() else {
            return link;
        };
        let opening = match last {
            ')' => '(',
            ']' => '[',
            '}' => '{',
            '.' | ',' | ';' | ':' | '!' | '?' | '\'' | '*' | '_' => {
                link = &link[..link.len() - 1];
                continue;
            }
            _ => return link,
        };
        if link.matches(opening).count() >= link.matches(last).count() {
            return link;
        }
        link = &link[..link.len() - 1];
    }
}

/// What a page says about itself, from the tags in its head.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PageInfo {
    pub title: Option<String>,
    pub description: Option<String>,
    pub site: Option<String>,
    /// The picture's address, made absolute against the page's.
    pub image: Option<String>,
}

impl PageInfo {
    /// Whether there is anything to show.
    pub fn is_empty(&self) -> bool {
        self.title.is_none() && self.description.is_none()
    }
}

/// How much of a page is read for its head.
pub const HEAD_LIMIT: usize = 512 * 1024;

/// Reads the Open Graph, Twitter card and plain tags of the page at `url`.
pub fn page_info(url: &str, html: &str) -> PageInfo {
    let mut cut = html.len().min(HEAD_LIMIT);
    while !html.is_char_boundary(cut) {
        cut -= 1;
    }
    let head = &html[..cut];
    let lower = head.to_ascii_lowercase();
    let head_end = lower.find("</head").unwrap_or(head.len());
    let (head, lower) = (&head[..head_end], &lower[..head_end]);

    let mut meta: Vec<(String, String)> = Vec::new();
    let mut at = 0;
    while let Some(found) = lower[at..].find("<meta") {
        let start = at + found + "<meta".len();
        let end = lower[start..].find('>').map_or(head.len(), |e| start + e);
        let attributes = attributes(&head[start..end]);
        let key = attributes
            .iter()
            .find(|(name, _)| name == "property" || name == "name")
            .map(|(_, value)| value.to_ascii_lowercase());
        let content = attributes
            .iter()
            .find(|(name, _)| name == "content")
            .map(|(_, value)| value.clone());
        if let (Some(key), Some(content)) = (key, content) {
            meta.push((key, content));
        }
        at = end;
    }
    let find = |keys: &[&str]| {
        keys.iter().find_map(|key| {
            meta.iter()
                .find(|(k, v)| k == key && !v.trim().is_empty())
                .map(|(_, v)| clean(v))
        })
    };
    let title = find(&["og:title", "twitter:title"]).or_else(|| {
        let start = lower.find("<title")?;
        let start = start + lower[start..].find('>')? + 1;
        let end = start + lower[start..].find("</title")?;
        Some(clean(&head[start..end])).filter(|t| !t.is_empty())
    });
    PageInfo {
        title,
        description: find(&["og:description", "twitter:description", "description"]),
        site: find(&["og:site_name"]),
        image: find(&[
            "og:image:secure_url",
            "og:image",
            "og:image:url",
            "twitter:image",
        ])
        .and_then(|image| absolute(url, &image)),
    }
}

/// The attributes of a tag, by lowercase name, their values unescaped.
fn attributes(tag: &str) -> Vec<(String, String)> {
    let mut found = Vec::new();
    let mut rest = tag;
    loop {
        rest = rest.trim_start_matches(|c: char| c.is_whitespace() || c == '/');
        let name_end = rest
            .find(|c: char| c.is_whitespace() || c == '=' || c == '/')
            .unwrap_or(rest.len());
        if name_end == 0 {
            return found;
        }
        let name = rest[..name_end].to_ascii_lowercase();
        rest = rest[name_end..].trim_start();
        let Some(after) = rest.strip_prefix('=') else {
            found.push((name, String::new()));
            continue;
        };
        rest = after.trim_start();
        let value;
        if let Some(quote) = rest.chars().next().filter(|c| *c == '"' || *c == '\'') {
            let inner = &rest[1..];
            let end = inner.find(quote).unwrap_or(inner.len());
            value = &inner[..end];
            rest = inner.get(end + 1..).unwrap_or("");
        } else {
            let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
            value = &rest[..end];
            rest = &rest[end..];
        }
        found.push((name, unescape(value)));
    }
}

/// Text from a page with its character references resolved and its space
/// collapsed, cut to a length a preview shows.
fn clean(text: &str) -> String {
    const LONGEST: usize = 300;
    let text = unescape(text);
    let mut text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if let Some((cut, _)) = text.char_indices().nth(LONGEST) {
        text.truncate(cut);
        text.push('…');
    }
    text
}

fn unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        rest = &rest[amp..];
        let Some(semi) = rest[..rest.len().min(12)].find(';') else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let entity = &rest[1..semi];
        let decoded = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some(' '),
            _ => entity
                .strip_prefix("#x")
                .or_else(|| entity.strip_prefix("#X"))
                .and_then(|hex| u32::from_str_radix(hex, 16).ok())
                .or_else(|| entity.strip_prefix('#').and_then(|n| n.parse().ok()))
                .and_then(char::from_u32),
        };
        match decoded {
            Some(c) => {
                out.push(c);
                rest = &rest[semi + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// `reference` made absolute against the page at `base`, if it is a web
/// address.
fn absolute(base: &str, reference: &str) -> Option<String> {
    let reference = reference.trim();
    if reference.starts_with("https://") || reference.starts_with("http://") {
        return Some(reference.to_owned());
    }
    let (scheme, rest) = base.split_once("://")?;
    if let Some(network) = reference.strip_prefix("//") {
        return Some(format!("{scheme}://{network}"));
    }
    let host_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let origin = format!("{scheme}://{}", &rest[..host_end]);
    if reference.starts_with('/') {
        return Some(format!("{origin}{reference}"));
    }
    if reference.contains(':') {
        // Another scheme, such as data: or javascript:.
        return None;
    }
    let path = &rest[host_end..];
    let path = &path[..path.find(['?', '#']).unwrap_or(path.len())];
    let directory = &path[..path.rfind('/').map_or(0, |i| i + 1)];
    let directory = if directory.is_empty() { "/" } else { directory };
    Some(format!("{origin}{directory}{reference}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_links_are_found_where_they_are() {
        let text = "a https://one.example/x, b “http://two.example” c xhttps://no.example";
        let found: Vec<&str> = all_links(text).into_iter().map(|r| &text[r]).collect();
        assert_eq!(found, vec!["https://one.example/x", "http://two.example"]);
    }

    #[test]
    fn links_are_found_without_the_sentence_around_them() {
        assert_eq!(
            first_link("see https://example.org/a."),
            Some("https://example.org/a")
        );
        assert_eq!(
            first_link("(https://en.wikipedia.org/wiki/Rust_(language))"),
            Some("https://en.wikipedia.org/wiki/Rust_(language)")
        );
        assert_eq!(
            first_link("first http://a.example, then https://b.example"),
            Some("http://a.example")
        );
        assert_eq!(
            first_link("<https://example.org/x?y=1>"),
            Some("https://example.org/x?y=1")
        );
        assert_eq!(first_link("no links here"), None);
        assert_eq!(first_link("https:// nothing"), None);
        assert_eq!(first_link("xhttps://example.org"), None);
    }

    #[test]
    fn page_tags_are_read_and_unescaped() {
        let html = r#"<!doctype html><html><head>
            <title>Fallback &amp; title</title>
            <meta property="og:title" content="The &quot;real&quot; title">
            <meta name=description content='A page &#8212; about &#x41;BC'>
            <meta property="og:site_name" content="Example">
            <meta property="og:image" content="/img/card.png" />
            </head><body><meta property="og:title" content="not in the head"></body>"#;
        let info = page_info("https://example.org/blog/post?id=1", html);
        assert_eq!(info.title.as_deref(), Some("The \"real\" title"));
        assert_eq!(info.description.as_deref(), Some("A page — about ABC"));
        assert_eq!(info.site.as_deref(), Some("Example"));
        assert_eq!(
            info.image.as_deref(),
            Some("https://example.org/img/card.png")
        );

        let plain = page_info("https://example.org/", "<title>\n  Just   a title </title>");
        assert_eq!(plain.title.as_deref(), Some("Just a title"));
        assert!(page_info("https://example.org/", "<p>nothing</p>").is_empty());
    }

    #[test]
    fn relative_images_resolve_against_the_page() {
        let page = "https://example.org/a/b.html";
        assert_eq!(
            absolute(page, "c.png").as_deref(),
            Some("https://example.org/a/c.png")
        );
        assert_eq!(
            absolute(page, "//cdn.example.net/c.png").as_deref(),
            Some("https://cdn.example.net/c.png")
        );
        assert_eq!(absolute(page, "data:image/png;base64,AAAA"), None);
        assert_eq!(
            absolute("https://example.org", "c.png").as_deref(),
            Some("https://example.org/c.png")
        );
    }
}
