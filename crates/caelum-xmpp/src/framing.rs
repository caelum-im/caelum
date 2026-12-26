// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! XMPP streams over transports that frame each element: WebSocket
//! (RFC 7395) and BOSH (XEP-0124, XEP-0206).
//!
//! tokio-xmpp reads and writes an RFC 6120 XML stream as bytes: a stream
//! header, top-level elements and a footer, with namespaces declared once
//! on the header. These transports instead carry each top-level element as
//! a document of its own, and stand for the header and footer with their
//! own elements or requests. [`FramedIo`] gives tokio-xmpp a byte stream
//! over such a transport: it splits what tokio-xmpp writes into [`Frame`]s
//! for the transport's task, and the task hands back the stream tokio-xmpp
//! expects to read (with [`stream_header`] and [`FOOTER`]).
//!
//! The splitting relies on the XML being well-formed, and on rxml writing
//! no DOCTYPE; what the server sends is checked again by tokio-xmpp's
//! parser.

use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::task::{Context, Poll, ready};

use futures_util::task::AtomicWaker;
use tokio::io::{AsyncBufRead, AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::mpsc;

pub const STREAM_NS: &str = "http://etherx.jabber.org/streams";

/// What a transport sends: the stream split at its top-level elements.
#[derive(Debug, PartialEq)]
pub enum Frame {
    /// The stream header, also when the stream restarts after SASL.
    Open(Header),
    /// A top-level element, as a document of its own.
    Element(String),
    /// The stream footer.
    Close,
}

/// The attributes of a stream header that carry over between framings.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Header {
    pub from: Option<String>,
    pub to: Option<String>,
    pub id: Option<String>,
    pub version: Option<String>,
    pub lang: Option<String>,
}

impl Header {
    pub fn from_attrs(attrs: &[(String, String)]) -> Self {
        let get = |name: &str| attr(attrs, name).map(str::to_owned);
        Self {
            from: get("from"),
            to: get("to"),
            id: get("id"),
            version: get("version"),
            lang: get("xml:lang"),
        }
    }

    /// The header's attributes, escaped, each with a leading space.
    pub fn attributes(&self) -> String {
        let mut out = String::new();
        for (name, value) in [
            ("from", &self.from),
            ("to", &self.to),
            ("id", &self.id),
            ("version", &self.version),
            ("xml:lang", &self.lang),
        ] {
            if let Some(value) = value {
                out.push_str(&format!(" {name}=\"{}\"", escape(value)));
            }
        }
        out
    }
}

/// The header tokio-xmpp reads at the start of the stream and after each
/// restart. tokio-xmpp requires version 1.0, which these transports imply.
pub fn stream_header(ns: &str, header: &Header) -> String {
    let header = Header {
        version: Some(header.version.clone().unwrap_or_else(|| "1.0".into())),
        ..header.clone()
    };
    format!(
        "<stream:stream xmlns=\"{}\" xmlns:stream=\"{STREAM_NS}\"{}>",
        escape(ns),
        header.attributes()
    )
}

pub const FOOTER: &str = "</stream:stream>";

pub fn attr<'a>(attrs: &'a [(String, String)], name: &str) -> Option<&'a str> {
    attrs
        .iter()
        .find(|(n, _)| n == name)
        .map(|(_, v)| v.as_str())
}

/// One piece of XML, as far as splitting at elements needs to know.
#[derive(Debug, PartialEq)]
enum Token {
    Text,
    Start {
        name: String,
        empty: bool,
    },
    End {
        name: String,
    },
    /// A comment, a processing instruction (the XML declaration) or CDATA.
    Other,
}

/// The token at the start of `buf` and its length, or `None` when `buf`
/// ends before it does. Text ends at the next `<` or with `buf`.
fn next_token(buf: &[u8]) -> io::Result<Option<(Token, usize)>> {
    let find = |from: usize, needle: &[u8]| {
        buf.get(from..)
            .and_then(|rest| rest.windows(needle.len()).position(|w| w == needle))
            .map(|i| from + i + needle.len())
    };
    if buf.is_empty() {
        return Ok(None);
    }
    if buf[0] != b'<' {
        let end = buf.iter().position(|&b| b == b'<').unwrap_or(buf.len());
        return Ok(Some((Token::Text, end)));
    }
    let skip = |end: Option<usize>| Ok(end.map(|end| (Token::Other, end)));
    if buf.starts_with(b"<!--") {
        return skip(find(4, b"-->"));
    }
    if buf.starts_with(b"<![CDATA[") {
        return skip(find(9, b"]]>"));
    }
    if buf.starts_with(b"<?") {
        return skip(find(2, b"?>"));
    }
    if buf.len() < 2 {
        return Ok(None);
    }
    if buf[1] == b'!' {
        // A DOCTYPE, or the start of a comment or CDATA not yet complete.
        if b"<!--".starts_with(&buf[..buf.len().min(4)])
            || b"<![CDATA[".starts_with(&buf[..buf.len().min(9)])
        {
            return Ok(None);
        }
        return Err(invalid("XMPP forbids DOCTYPE declarations"));
    }
    // A tag ends at the first `>` outside quotes.
    let mut quote = None;
    let mut end = None;
    for (i, &b) in buf.iter().enumerate().skip(1) {
        match (quote, b) {
            (None, b'"' | b'\'') => quote = Some(b),
            (Some(q), _) if b == q => quote = None,
            (None, b'>') => {
                end = Some(i + 1);
                break;
            }
            _ => {}
        }
    }
    let Some(end) = end else { return Ok(None) };
    let tag = std::str::from_utf8(&buf[..end]).map_err(|_| invalid("XML is not UTF-8"))?;
    if let Some(rest) = tag.strip_prefix("</") {
        let name = rest.trim_end_matches('>').trim().to_owned();
        return Ok(Some((Token::End { name }, end)));
    }
    let empty = tag.ends_with("/>");
    Ok(Some((
        Token::Start {
            name: tag_name(tag).to_owned(),
            empty,
        },
        end,
    )))
}

fn tag_name(tag: &str) -> &str {
    let rest = tag.trim_start_matches('<');
    let end = rest
        .find(|c: char| c.is_ascii_whitespace() || c == '/' || c == '>')
        .unwrap_or(rest.len());
    &rest[..end]
}

/// The name and attributes of the element `text` starts with, after any
/// XML declaration.
pub fn first_tag(text: &str) -> io::Result<(String, Vec<(String, String)>)> {
    let mut rest = text.trim_start();
    loop {
        match next_token(rest.as_bytes())? {
            Some((Token::Other, len)) => rest = rest[len..].trim_start(),
            Some((Token::Start { name, .. }, len)) => {
                return Ok((name, tag_attributes(&rest[..len])?));
            }
            _ => return Err(invalid("not an element")),
        }
    }
}

/// The attributes of a start tag, unescaped, in order.
pub fn tag_attributes(tag: &str) -> io::Result<Vec<(String, String)>> {
    let name = tag_name(tag);
    let start = tag.find(name).unwrap_or(0) + name.len();
    let mut rest = tag[start..]
        .trim_end_matches('>')
        .trim_end_matches('/')
        .trim_start();
    let mut attrs = Vec::new();
    while !rest.is_empty() {
        let eq = rest
            .find('=')
            .ok_or_else(|| invalid("attribute without value"))?;
        let name = rest[..eq].trim().to_owned();
        let value = rest[eq + 1..].trim_start();
        let quote = value
            .chars()
            .next()
            .filter(|c| *c == '"' || *c == '\'')
            .ok_or_else(|| invalid("unquoted attribute"))?;
        let close = value[1..]
            .find(quote)
            .ok_or_else(|| invalid("unterminated attribute"))?;
        attrs.push((name, unescape(&value[1..1 + close])?));
        rest = value[close + 2..].trim_start();
    }
    Ok(attrs)
}

/// What [`Splitter`] finds: the root element's start and end, and each of
/// its children.
#[derive(Debug, PartialEq)]
pub enum Piece {
    /// The root's start tag, with its attributes. With `resets`, a new root
    /// start may also come in place of a child.
    Root(Vec<(String, String)>),
    /// A child of the root, as written.
    Child(String),
    /// The root's end.
    End,
}

/// Splits XML, given in parts, at the children of its root element.
pub struct Splitter {
    root: &'static str,
    /// Whether the root may start again: tokio-xmpp's stream restarts.
    resets: bool,
    buf: Vec<u8>,
    /// Where the next token starts in `buf`.
    pos: usize,
    /// Where the child being read starts in `buf`.
    child: Option<usize>,
    depth: usize,
}

impl Splitter {
    pub fn new(root: &'static str, resets: bool) -> Self {
        Self {
            root,
            resets,
            buf: Vec::new(),
            pos: 0,
            child: None,
            depth: 0,
        }
    }

    pub fn push(&mut self, data: &[u8]) -> io::Result<Vec<Piece>> {
        self.buf.extend_from_slice(data);
        let mut pieces = Vec::new();
        while let Some((token, len)) = next_token(&self.buf[self.pos..])? {
            let start = self.pos;
            self.pos += len;
            let tag = || std::str::from_utf8(&self.buf[start..start + len]).unwrap_or("");
            match token {
                Token::Start { name, empty }
                    if name == self.root && (self.depth == 0 || self.resets && self.depth == 1) =>
                {
                    pieces.push(Piece::Root(tag_attributes(tag())?));
                    self.depth = 1;
                    if empty {
                        pieces.push(Piece::End);
                        self.depth = 0;
                    }
                }
                Token::End { name } if self.depth == 1 => {
                    if name != self.root {
                        return Err(invalid("mismatched end of the stream"));
                    }
                    pieces.push(Piece::End);
                    self.depth = 0;
                }
                Token::Start { empty, .. } if self.depth >= 1 => {
                    if self.depth == 1 {
                        self.child = Some(start);
                    }
                    if !empty {
                        self.depth += 1;
                    } else if self.depth == 1 {
                        pieces.push(self.take_child()?);
                    }
                }
                Token::End { .. } if self.depth >= 2 => {
                    self.depth -= 1;
                    if self.depth == 1 {
                        pieces.push(self.take_child()?);
                    }
                }
                Token::Start { .. } | Token::End { .. } => {
                    return Err(invalid("element outside the stream"));
                }
                Token::Text if self.depth <= 1 => {
                    let text = &self.buf[start..self.pos];
                    // Whitespace between elements is a keepalive.
                    if !text.iter().all(u8::is_ascii_whitespace) {
                        return Err(invalid("text outside an element"));
                    }
                }
                Token::Text | Token::Other => {}
            }
        }
        // Keep only what is still needed: the child being read, or the
        // incomplete token.
        let keep = self.child.unwrap_or(self.pos).min(self.pos);
        self.buf.drain(..keep);
        self.pos -= keep;
        if let Some(child) = &mut self.child {
            *child -= keep;
        }
        Ok(pieces)
    }

    fn take_child(&mut self) -> io::Result<Piece> {
        let start = self.child.take().unwrap_or(0);
        let text = std::str::from_utf8(&self.buf[start..self.pos])
            .map_err(|_| invalid("XML is not UTF-8"))?;
        Ok(Piece::Child(text.to_owned()))
    }

    /// Whether everything given so far ended with the root.
    pub fn is_complete(&self) -> bool {
        self.depth == 0 && self.buf[self.pos..].iter().all(u8::is_ascii_whitespace)
    }
}

/// Adds the namespace declarations `decls` makes to the start of `element`
/// where it has none of its own: what the stream header (or a BOSH body)
/// declared, which the element no longer sits in. A prefix is only
/// declared where the element uses it.
pub fn declare(element: &str, decls: &[(&str, &str)]) -> io::Result<String> {
    let tag_end = match next_token(element.as_bytes())? {
        Some((Token::Start { .. }, end)) => end,
        _ => return Err(invalid("not an element")),
    };
    let own = tag_attributes(&element[..tag_end])?;
    let mut added = String::new();
    for (name, value) in decls {
        if attr(&own, name).is_some() {
            continue;
        }
        if let Some(prefix) = name.strip_prefix("xmlns:")
            && !element.contains(&format!("{prefix}:"))
        {
            continue;
        }
        added.push_str(&format!(" {name}=\"{}\"", escape(value)));
    }
    let name_end = 1 + tag_name(element).len();
    Ok(format!(
        "{}{added}{}",
        &element[..name_end],
        &element[name_end..]
    ))
}

pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c => out.push(c),
        }
    }
    out
}

fn unescape(text: &str) -> io::Result<String> {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let semi = rest[amp..]
            .find(';')
            .ok_or_else(|| invalid("unterminated entity"))?;
        let entity = &rest[amp + 1..amp + semi];
        let c = match entity {
            "amp" => '&',
            "lt" => '<',
            "gt" => '>',
            "quot" => '"',
            "apos" => '\'',
            _ => entity
                .strip_prefix("#x")
                .map(|hex| u32::from_str_radix(hex, 16))
                .or_else(|| entity.strip_prefix('#').map(str::parse))
                .and_then(Result::ok)
                .and_then(char::from_u32)
                .ok_or_else(|| invalid("unknown entity"))?,
        };
        out.push(c);
        rest = &rest[amp + semi + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

pub fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.to_owned())
}

/// Frames a transport task has written out, and whether it has ended.
#[derive(Default)]
struct Progress {
    sent: AtomicU64,
    ended: AtomicBool,
    waker: AtomicWaker,
}

/// A transport's end of a [`FramedIo`], for its task.
pub struct Link {
    pub frames: mpsc::UnboundedReceiver<Frame>,
    inbound: mpsc::UnboundedSender<io::Result<Vec<u8>>>,
    progress: Arc<Progress>,
    /// The stream's default namespace, for [`stream_header`].
    pub ns: &'static str,
}

impl Link {
    /// Passes received stream bytes to tokio-xmpp.
    pub fn deliver(&self, bytes: impl Into<Vec<u8>>) {
        let bytes = bytes.into();
        if !bytes.is_empty() {
            let _ = self.inbound.send(Ok(bytes));
        }
    }

    /// Fails the stream; the task should end after this.
    pub fn fail(&self, error: io::Error) {
        log::debug!("XMPP transport failed: {error}");
        let _ = self.inbound.send(Err(error));
    }

    /// Counts `n` more frames as written out.
    pub fn sent(&self, n: usize) {
        self.progress.sent.fetch_add(n as u64, Ordering::AcqRel);
        self.progress.waker.wake();
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        self.progress.ended.store(true, Ordering::Release);
        self.progress.waker.wake();
    }
}

/// A byte stream for tokio-xmpp over a transport task's [`Link`].
pub struct FramedIo {
    splitter: Splitter,
    ns: &'static str,
    frames: mpsc::UnboundedSender<Frame>,
    queued: u64,
    progress: Arc<Progress>,
    inbound: mpsc::UnboundedReceiver<io::Result<Vec<u8>>>,
    read: Vec<u8>,
    read_pos: usize,
}

impl FramedIo {
    pub fn new(ns: &'static str) -> (Self, Link) {
        let (frames_tx, frames_rx) = mpsc::unbounded_channel();
        let (inbound_tx, inbound_rx) = mpsc::unbounded_channel();
        let progress = Arc::new(Progress::default());
        let io = Self {
            splitter: Splitter::new("stream:stream", true),
            ns,
            frames: frames_tx,
            queued: 0,
            progress: progress.clone(),
            inbound: inbound_rx,
            read: Vec::new(),
            read_pos: 0,
        };
        let link = Link {
            frames: frames_rx,
            inbound: inbound_tx,
            progress,
            ns,
        };
        (io, link)
    }

    fn frame(&self, piece: Piece) -> io::Result<Frame> {
        Ok(match piece {
            Piece::Root(attrs) => Frame::Open(Header::from_attrs(&attrs)),
            Piece::Child(element) => Frame::Element(declare(
                &element,
                &[("xmlns", self.ns), ("xmlns:stream", STREAM_NS)],
            )?),
            Piece::End => Frame::Close,
        })
    }
}

fn gone() -> io::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, "the connection is closed")
}

impl AsyncRead for FramedIo {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let available = ready!(self.as_mut().poll_fill_buf(cx))?;
        let n = available.len().min(buf.remaining());
        buf.put_slice(&available[..n]);
        self.consume(n);
        Poll::Ready(Ok(()))
    }
}

impl AsyncBufRead for FramedIo {
    fn poll_fill_buf(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<&[u8]>> {
        let this = self.get_mut();
        while this.read_pos == this.read.len() {
            match ready!(this.inbound.poll_recv(cx)) {
                Some(Ok(bytes)) => {
                    this.read = bytes;
                    this.read_pos = 0;
                }
                Some(Err(e)) => return Poll::Ready(Err(e)),
                // The transport ended: end of file.
                None => return Poll::Ready(Ok(&[])),
            }
        }
        Poll::Ready(Ok(&this.read[this.read_pos..]))
    }

    fn consume(self: Pin<&mut Self>, amt: usize) {
        let this = self.get_mut();
        this.read_pos = (this.read_pos + amt).min(this.read.len());
    }
}

impl AsyncWrite for FramedIo {
    fn poll_write(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        for piece in this.splitter.push(buf)? {
            let frame = this.frame(piece)?;
            this.frames.send(frame).map_err(|_| gone())?;
            this.queued += 1;
        }
        Poll::Ready(Ok(buf.len()))
    }

    /// Ready once the transport has written out every frame so far.
    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let done = |p: &Progress| {
            if p.sent.load(Ordering::Acquire) >= this.queued {
                Some(Ok(()))
            } else if p.ended.load(Ordering::Acquire) {
                Some(Err(gone()))
            } else {
                None
            }
        };
        if let Some(result) = done(&this.progress) {
            return Poll::Ready(result);
        }
        this.progress.waker.register(cx.waker());
        match done(&this.progress) {
            Some(result) => Poll::Ready(result),
            None => Poll::Pending,
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.poll_flush(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn split(root: &'static str, resets: bool, parts: &[&str]) -> Vec<Piece> {
        let mut splitter = Splitter::new(root, resets);
        parts
            .iter()
            .flat_map(|p| splitter.push(p.as_bytes()).unwrap())
            .collect()
    }

    #[test]
    fn splits_a_stream_written_in_pieces() {
        let stream = "<?xml version='1.0'?><stream:stream xmlns='jabber:client' \
            xmlns:stream='http://etherx.jabber.org/streams' to='example.org' version='1.0'>\
            <auth xmlns='urn:ietf:params:xml:ns:xmpp-sasl' mechanism='PLAIN'>AGE=</auth> \
            <stream:stream xmlns='jabber:client' xmlns:stream='http://etherx.jabber.org/streams' to='example.org' version='1.0'>\
            <message to='a@b' title='x>y'><body>1 &lt; 2</body><x xmlns='urn:x'/></message>\
            <r xmlns='urn:xmpp:sm:3'/></stream:stream>";
        // Every split position gives the same pieces.
        let whole = split("stream:stream", true, &[stream]);
        for at in 1..stream.len() {
            if !stream.is_char_boundary(at) {
                continue;
            }
            let (a, b) = stream.split_at(at);
            assert_eq!(
                split("stream:stream", true, &[a, b]),
                whole,
                "split at {at}"
            );
        }
        assert_eq!(whole.len(), 6);
        let Piece::Root(attrs) = &whole[0] else {
            panic!()
        };
        assert_eq!(attr(attrs, "to"), Some("example.org"));
        assert!(
            matches!(&whole[1], Piece::Child(c) if c.starts_with("<auth") && c.ends_with("</auth>"))
        );
        assert!(matches!(&whole[2], Piece::Root(_)));
        assert!(matches!(&whole[3], Piece::Child(c) if c.contains("1 &lt; 2")));
        assert_eq!(whole[4], Piece::Child("<r xmlns='urn:xmpp:sm:3'/>".into()));
        assert_eq!(whole[5], Piece::End);
    }

    #[test]
    fn rejects_what_is_no_stream() {
        let mut splitter = Splitter::new("stream:stream", true);
        assert!(splitter.push(b"<message/>").is_err());
        let mut splitter = Splitter::new("body", false);
        assert!(splitter.push(b"<body>text</body>").is_err());
        let mut splitter = Splitter::new("body", false);
        assert!(splitter.push(b"<!DOCTYPE body><body/>").is_err());
    }

    #[test]
    fn splits_a_bosh_body() {
        let body = "<body xmlns='http://jabber.org/protocol/httpbind' \
            xmlns:stream='http://etherx.jabber.org/streams' sid='s&amp;1'>\
            <stream:features><mechanisms xmlns='urn:ietf:params:xml:ns:xmpp-sasl'/></stream:features>\
            <message xmlns='jabber:client'><body><![CDATA[a</body>]]></body></message></body>";
        let mut splitter = Splitter::new("body", false);
        let pieces = splitter.push(body.as_bytes()).unwrap();
        assert!(splitter.is_complete());
        let Piece::Root(attrs) = &pieces[0] else {
            panic!()
        };
        assert_eq!(attr(attrs, "sid"), Some("s&1"));
        assert_eq!(pieces.len(), 4);
        assert!(matches!(&pieces[2], Piece::Child(c) if c.ends_with("]]></body></message>")));
        assert_eq!(
            split("body", false, &["<body type='terminate'/>"]),
            vec![
                Piece::Root(vec![("type".into(), "terminate".into())]),
                Piece::End
            ]
        );
    }

    #[test]
    fn declares_what_the_header_declared() {
        let decls = [("xmlns", "jabber:client"), ("xmlns:stream", STREAM_NS)];
        assert_eq!(
            declare("<message to='a'><body/></message>", &decls).unwrap(),
            "<message xmlns=\"jabber:client\" to='a'><body/></message>"
        );
        assert_eq!(
            declare("<r xmlns='urn:xmpp:sm:3'/>", &decls).unwrap(),
            "<r xmlns='urn:xmpp:sm:3'/>"
        );
        assert_eq!(
            declare("<stream:error><x/></stream:error>", &decls).unwrap(),
            format!(
                "<stream:error xmlns=\"jabber:client\" xmlns:stream=\"{STREAM_NS}\"><x/></stream:error>"
            )
        );
    }

    #[test]
    fn writes_stream_headers() {
        let header = Header {
            from: Some("example.org".into()),
            id: Some("a\"b".into()),
            ..Default::default()
        };
        assert_eq!(
            stream_header("jabber:client", &header),
            format!(
                "<stream:stream xmlns=\"jabber:client\" xmlns:stream=\"{STREAM_NS}\" \
                 from=\"example.org\" id=\"a&quot;b\" version=\"1.0\">"
            )
        );
        assert_eq!(unescape("&#x41;&#66;&amp;").unwrap(), "AB&");
    }

    #[tokio::test]
    async fn frames_what_tokio_xmpp_writes() {
        use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _};
        let (mut io, mut link) = FramedIo::new("jabber:client");
        io.write_all(b"<stream:stream xmlns='jabber:client' xmlns:stream='http://etherx.jabber.org/streams' to='x' version='1.0'><presence/>")
            .await
            .unwrap();
        assert_eq!(
            link.frames.recv().await,
            Some(Frame::Open(Header {
                to: Some("x".into()),
                version: Some("1.0".into()),
                ..Default::default()
            }))
        );
        assert_eq!(
            link.frames.recv().await,
            Some(Frame::Element("<presence xmlns=\"jabber:client\"/>".into()))
        );
        // Flushing waits for the transport to write both frames.
        let flush = tokio::spawn(async move {
            io.flush().await.unwrap();
            io
        });
        tokio::task::yield_now().await;
        assert!(!flush.is_finished());
        link.sent(2);
        let mut io = flush.await.unwrap();
        link.deliver("<stream:stream>");
        assert_eq!(io.fill_buf().await.unwrap(), b"<stream:stream>");
        io.consume(15);
        drop(link);
        assert!(io.fill_buf().await.unwrap().is_empty());
        assert!(io.write_all(b"<presence/>").await.is_err());
    }
}
