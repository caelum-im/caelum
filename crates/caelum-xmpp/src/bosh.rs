// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! XMPP over BOSH (XEP-0124, XEP-0206): HTTP long polling.
//!
//! Every request posts a `<body/>` wrapper holding the elements to send,
//! and the server answers it with the elements that arrived for the
//! client, holding it open until there are some. One request is always
//! open for that; elements to send go in another. Requests carry
//! consecutive ids (`rid`), and responses are read in that order whatever
//! order they arrive in.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io;
#[cfg(not(target_family = "wasm"))]
use std::pin::Pin;
#[cfg(not(target_family = "wasm"))]
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;

use caelum_core::rt::time::Instant;
use futures_util::StreamExt as _;
use futures_util::stream::FuturesUnordered;
use reqwest::Url;
use tokio::sync::oneshot;
use tokio_xmpp::jid::Jid;
use tokio_xmpp::xmlstream::{PendingFeaturesRecv, StreamHeader, Timeouts, initiate_stream};

use crate::framing::{
    FOOTER, Frame, FramedIo, Header, Link, Piece, Splitter, attr, declare, escape, invalid,
    stream_header,
};

const HTTPBIND_NS: &str = "http://jabber.org/protocol/httpbind";
const XBOSH_NS: &str = "urn:xmpp:xbosh";
/// The longest the server may hold a request, in seconds.
const WAIT: u64 = 60;
/// How often a request is sent again after a network error.
const RETRIES: u32 = 2;
/// How long the stream gets to add to what a response asks for before
/// the next empty request goes out.
const POLL_DELAY: Duration = Duration::from_millis(20);
/// The least time between requests while one is open.
const SPACING: Duration = Duration::from_millis(250);
/// How long hibernation waits for requests with elements to go out.
const HIBERNATE_GRACE: Duration = Duration::from_secs(2);

/// Opens a stream as `jid` through the BOSH service at `url` (`https://`).
pub async fn connect(
    url: &Url,
    jid: &Jid,
    ns: &'static str,
    timeouts: Timeouts,
) -> Result<PendingFeaturesRecv<FramedIo>, tokio_xmpp::Error> {
    let (io, link) = FramedIo::new(ns);
    // The session starts when tokio-xmpp writes the stream header.
    caelum_core::rt::spawn(run(crate::media::client(), url.clone(), link));
    let bare = jid.to_bare();
    Ok(initiate_stream(
        io,
        ns,
        StreamHeader {
            to: Some(jid.domain().as_str().into()),
            from: Some(bare.as_str().into()),
            id: None,
        },
        timeouts,
    )
    .await?)
}

/// A response's `<body/>`: its attributes and the elements it holds.
#[derive(Debug)]
struct Response {
    attrs: Vec<(String, String)>,
    elements: Vec<String>,
}

impl Response {
    fn parse(text: &str) -> io::Result<Self> {
        let mut splitter = Splitter::new("body", false);
        let mut pieces = splitter.push(text.as_bytes())?.into_iter();
        if !splitter.is_complete() {
            return Err(invalid("incomplete BOSH response"));
        }
        let Some(Piece::Root(attrs)) = pieces.next() else {
            return Err(invalid("not a BOSH response"));
        };
        if attr(&attrs, "xmlns") != Some(HTTPBIND_NS) {
            return Err(invalid("not a BOSH response"));
        }
        // The elements may use prefixes the body declared, such as
        // `stream:` for stream features.
        let decls: Vec<_> = attrs
            .iter()
            .filter(|(name, _)| name.starts_with("xmlns:"))
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect();
        let elements = pieces
            .filter_map(|piece| match piece {
                Piece::Child(element) => Some(declare(&element, &decls)),
                _ => None,
            })
            .collect::<io::Result<_>>()?;
        Ok(Self { attrs, elements })
    }

    fn attr(&self, name: &str) -> Option<&str> {
        attr(&self.attrs, name)
    }

    fn terminates(&self) -> bool {
        self.attr("type") == Some("terminate")
    }

    /// Why the server ended the session, if it says.
    fn condition(&self) -> String {
        self.attr("condition")
            .unwrap_or("no reason given")
            .to_owned()
    }
}

struct Session {
    http: reqwest::Client,
    url: Url,
    link: Link,
    sid: String,
    /// The next request's id.
    rid: u64,
    /// How many requests the server lets be open at once.
    requests: usize,
    /// How long to wait between empty requests when only one may be open.
    polling: Duration,
    wait: u64,
    /// The JID domain, for restarts.
    to: String,
    /// The stream header the server's first response stands for, given
    /// again on each restart.
    header: Header,
}

async fn run(http: reqwest::Client, url: Url, mut link: Link) {
    let Some(Frame::Open(open)) = link.frames.recv().await else {
        return;
    };
    match Session::start(http, url, link, open).await {
        Ok(session) => session.run().await,
        Err((link, e)) => link.fail(e),
    }
}

impl Session {
    async fn start(
        http: reqwest::Client,
        url: Url,
        link: Link,
        open: Header,
    ) -> Result<Self, (Link, io::Error)> {
        // Ids start at random, leaving room below 2^53 (XEP-0124 §5).
        let rid = getrandom::u64().unwrap_or_default() % (1 << 40) + 1;
        let to = open.to.clone().unwrap_or_default();
        let from = open
            .from
            .as_ref()
            .map(|from| format!(" from=\"{}\"", escape(from)))
            .unwrap_or_default();
        let body = format!(
            "<body xmlns=\"{HTTPBIND_NS}\" xmlns:xmpp=\"{XBOSH_NS}\" \
             content=\"text/xml; charset=utf-8\" hold=\"1\" rid=\"{rid}\" to=\"{}\"{from} \
             ver=\"1.6\" wait=\"{WAIT}\" xml:lang=\"en\" xmpp:version=\"1.0\"/>",
            escape(&to)
        );
        // The header is out once the request asking for the session is.
        link.sent(1);
        let response = match post(
            &http,
            &url,
            body,
            Duration::from_secs(WAIT + 20),
            oneshot::channel().0,
        )
        .await
        {
            Ok(response) => response,
            Err(e) => return Err((link, e)),
        };
        if response.terminates() {
            let e = io::Error::other(format!(
                "the BOSH service refused the session: {}",
                response.condition()
            ));
            return Err((link, e));
        }
        let Some(sid) = response.attr("sid") else {
            return Err((link, invalid("the BOSH service gave no session id")));
        };
        let number = |name, default: u64| {
            response
                .attr(name)
                .and_then(|v| v.parse().ok())
                .unwrap_or(default)
        };
        let header = Header {
            from: response
                .attr("from")
                .map(str::to_owned)
                .or(Some(to.clone())),
            to: None,
            id: response.attr("authid").map(str::to_owned),
            version: response.attr("xmpp:version").map(str::to_owned),
            lang: response.attr("xml:lang").map(str::to_owned),
        };
        let session = Self {
            sid: sid.to_owned(),
            rid: rid + 1,
            requests: number("requests", 2).clamp(1, 2) as usize,
            polling: Duration::from_secs(number("polling", 0)),
            wait: number("wait", WAIT).min(WAIT),
            http,
            url,
            link,
            to,
            header,
        };
        session
            .link
            .deliver(stream_header(session.link.ns, &session.header) + &response.elements.concat());
        Ok(session)
    }

    fn body(&self, rid: u64, extra: &str, payload: &str) -> String {
        let attrs = format!(
            "xmlns=\"{HTTPBIND_NS}\" rid=\"{rid}\" sid=\"{}\"{extra}",
            escape(&self.sid)
        );
        if payload.is_empty() {
            format!("<body {attrs}/>")
        } else {
            format!("<body {attrs}>{payload}</body>")
        }
    }

    /// The next request for what `queue` holds: a restart on its own, or
    /// the elements up to the next restart, ending the session if the
    /// stream closes after them. `None` if the queue is empty.
    fn next_request(&self, rid: u64, queue: &mut VecDeque<Frame>) -> Option<(String, usize, bool)> {
        if let Some(Frame::Open(_)) = queue.front() {
            queue.pop_front();
            // What arrives after this belongs to the new stream.
            self.link.deliver(stream_header(self.link.ns, &self.header));
            let extra = format!(
                " xmlns:xmpp=\"{XBOSH_NS}\" to=\"{}\" xml:lang=\"en\" xmpp:restart=\"true\"",
                escape(&self.to)
            );
            return Some((self.body(rid, &extra, ""), 1, false));
        }
        let mut payload = String::new();
        let mut count = 0;
        let mut terminate = false;
        while let Some(frame) = queue.pop_front() {
            count += 1;
            match frame {
                Frame::Element(element) => payload.push_str(&element),
                Frame::Close => {
                    terminate = true;
                    break;
                }
                Frame::Open(header) => {
                    queue.push_front(Frame::Open(header));
                    count -= 1;
                    break;
                }
            }
        }
        if count == 0 {
            return None;
        }
        let extra = if terminate { " type=\"terminate\"" } else { "" };
        Some((self.body(rid, extra, &payload), count, terminate))
    }

    async fn run(mut self) {
        let mut queue = VecDeque::new();
        let mut in_flight = FuturesUnordered::new();
        // Responses that arrived before those of earlier requests.
        let mut arrived = BTreeMap::new();
        let mut next_response = self.rid;
        // Requests that carry elements, until answered.
        let mut carrying = BTreeSet::new();
        let mut terminate_rid = None;
        // The last request until its body is handed to its connection.
        let mut written: Option<oneshot::Receiver<()>> = None;
        let mut frames_closed = false;
        let mut grace = Instant::now();
        // When the last request went out, and since when none is open.
        let mut last_sent = Instant::now();
        let mut idle_since = Instant::now();
        let mut next_poll = Instant::now();
        let timeout = Duration::from_secs(self.wait + 20);
        loop {
            let now = Instant::now();
            let mut wake = None;
            // ejabberd answers nothing while a request is missing before
            // one it has (held for `wait`), and its connections pass
            // requests on in no set order. So requests go out one after
            // the other, and apart while one is open.
            while written.is_none() && terminate_rid.is_none() && in_flight.len() < self.requests {
                if !in_flight.is_empty() && now < last_sent + SPACING {
                    if !queue.is_empty() {
                        wake = Some(last_sent + SPACING);
                    }
                    break;
                }
                let rid = self.rid;
                let (body, count, terminate) = match self.next_request(rid, &mut queue) {
                    Some(request) => request,
                    // Keep one request open for the server to answer with
                    // what arrives, once the stream had a moment to add
                    // to it what it answers right away.
                    None if in_flight.is_empty() && !frames_closed => {
                        let due = (idle_since + POLL_DELAY).max(next_poll);
                        if now < due {
                            wake = Some(due);
                            break;
                        }
                        next_poll = now + self.polling;
                        (self.body(rid, "", ""), 0, false)
                    }
                    None => break,
                };
                self.rid += 1;
                last_sent = now;
                if count > 0 {
                    carrying.insert(rid);
                }
                if terminate {
                    terminate_rid = Some(rid);
                }
                let (http, url) = (self.http.clone(), self.url.clone());
                log::trace!(
                    "BOSH {} rid {rid}: {count} frames, {} open",
                    self.sid,
                    in_flight.len()
                );
                let (signal, handed) = oneshot::channel();
                written = Some(handed);
                in_flight
                    .push(async move { (rid, post(&http, &url, body, timeout, signal).await) });
                self.link.sent(count);
            }
            // Hibernating: the stream is left to the server once what was
            // written has gone out.
            if frames_closed && terminate_rid.is_none() {
                if (queue.is_empty() && carrying.is_empty()) || now >= grace {
                    return;
                }
                wake = Some(wake.map_or(grace, |w: Instant| w.min(grace)));
            }
            tokio::select! {
                frame = self.link.frames.recv(), if !frames_closed => match frame {
                    Some(frame) => queue.push_back(frame),
                    None => {
                        frames_closed = true;
                        grace = Instant::now() + HIBERNATE_GRACE;
                    }
                },
                Some((rid, result)) = in_flight.next(), if !in_flight.is_empty() => {
                    log::trace!("BOSH {} rid {rid} answered", self.sid);
                    arrived.insert(rid, result);
                    while let Some(result) = arrived.remove(&next_response) {
                        let rid = next_response;
                        next_response += 1;
                        carrying.remove(&rid);
                        let response = match result {
                            Ok(response) => response,
                            Err(e) => {
                                self.link.fail(e);
                                return;
                            }
                        };
                        idle_since = Instant::now();
                        self.link.deliver(response.elements.concat());
                        if response.terminates() || terminate_rid == Some(rid) {
                            if terminate_rid.is_none() {
                                log::info!("BOSH session ended: {}", response.condition());
                            }
                            self.link.deliver(FOOTER);
                            return;
                        }
                    }
                },
                _ = async { written.as_mut().unwrap().await }, if written.is_some() => {
                    log::trace!("BOSH {} written", self.sid);
                    written = None;
                }
                _ = caelum_core::rt::time::sleep_until(wake.unwrap_or(now)), if wake.is_some() => {},
                else => return,
            }
        }
    }
}

/// A request body that tells, by dropping `handed`, when the connection
/// takes it to write after the headers.
#[cfg(not(target_family = "wasm"))]
struct SignallingBody {
    data: Option<Bytes>,
    handed: Option<oneshot::Sender<()>>,
}

#[cfg(not(target_family = "wasm"))]
impl http_body::Body for SignallingBody {
    type Data = Bytes;
    type Error = std::convert::Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
    ) -> Poll<Option<Result<http_body::Frame<Bytes>, Self::Error>>> {
        self.handed = None;
        Poll::Ready(
            self.data
                .take()
                .map(|data| Ok(http_body::Frame::data(data))),
        )
    }

    fn is_end_stream(&self) -> bool {
        self.data.is_none()
    }

    fn size_hint(&self) -> http_body::SizeHint {
        http_body::SizeHint::with_exact(self.data.as_ref().map_or(0, |d| d.len() as u64))
    }
}

/// Posts a body and reads the response, sending it again with the same
/// id after a network error, as XEP-0124 §14 allows. `handed` is dropped
/// once the first attempt's body is handed to its connection, or fails.
async fn post(
    http: &reqwest::Client,
    url: &Url,
    body: String,
    timeout: Duration,
    handed: oneshot::Sender<()>,
) -> io::Result<Response> {
    log::trace!(target: "caelum_xmpp::bosh::wire", "SEND {body}");
    let body = Bytes::from(body);
    let mut handed = Some(handed);
    let mut retries = 0;
    let text = loop {
        let request = http
            .post(url.clone())
            .header(reqwest::header::CONTENT_TYPE, "text/xml; charset=utf-8")
            .timeout(timeout);
        #[cfg(not(target_family = "wasm"))]
        let request = request
            .header(reqwest::header::CONTENT_LENGTH, body.len())
            .body(reqwest::Body::wrap(SignallingBody {
                data: Some(body.clone()),
                handed: handed.take(),
            }));
        // fetch takes the whole body with the request.
        #[cfg(target_family = "wasm")]
        let request = {
            handed.take();
            request.body(body.clone())
        };
        let result = request.send().await;
        let result = match result {
            Ok(response) if !response.status().is_success() => {
                return Err(io::Error::other(format!(
                    "the BOSH service answered {}",
                    response.status()
                )));
            }
            Ok(response) => response.text().await,
            Err(e) => Err(e),
        };
        match result {
            Ok(text) => break text,
            Err(e) if retries < RETRIES => {
                retries += 1;
                log::debug!(
                    "BOSH request failed, sending it again: {:#}",
                    anyhow::Error::new(e)
                );
                // Usually a kept-alive connection the server had just
                // closed. Sent again at once, the request still reaches
                // the server before the next one (see SPACING).
                if retries > 1 {
                    caelum_core::rt::time::sleep(Duration::from_secs(1)).await;
                }
            }
            Err(e) => return Err(io::Error::other(e)),
        }
    };
    log::trace!(target: "caelum_xmpp::bosh::wire", "RECV {text}");
    Response::parse(&text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_responses() {
        let response = Response::parse(
            "<body xmlns='http://jabber.org/protocol/httpbind' xmlns:stream='http://etherx.jabber.org/streams' \
             sid='abc' requests='2' authid='i1' xmpp:version='1.0' xmlns:xmpp='urn:xmpp:xbosh'>\
             <stream:features><bind xmlns='urn:ietf:params:xml:ns:xmpp-bind'/></stream:features></body>",
        )
        .unwrap();
        assert_eq!(response.attr("sid"), Some("abc"));
        assert_eq!(
            response.elements,
            vec![
                "<stream:features xmlns:stream=\"http://etherx.jabber.org/streams\">\
                 <bind xmlns='urn:ietf:params:xml:ns:xmpp-bind'/></stream:features>"
            ]
        );
        assert!(!response.terminates());
        let ended = Response::parse(
            "<body xmlns='http://jabber.org/protocol/httpbind' type='terminate' condition='item-not-found'/>",
        )
        .unwrap();
        assert!(ended.terminates());
        assert_eq!(ended.condition(), "item-not-found");
        assert!(Response::parse("<body xmlns='other'/>").is_err());
        assert!(Response::parse("<body xmlns='http://jabber.org/protocol/httpbind'>").is_err());
    }

    fn session() -> Session {
        Session {
            http: reqwest::Client::new(),
            url: "https://example.org/http-bind".parse().unwrap(),
            link: FramedIo::new("jabber:client").1,
            sid: "s".into(),
            rid: 5,
            requests: 2,
            polling: Duration::ZERO,
            wait: WAIT,
            to: "example.org".into(),
            header: Header::default(),
        }
    }

    #[test]
    fn batches_elements_until_a_restart() {
        let session = session();
        let mut queue = VecDeque::from([
            Frame::Element("<a/>".into()),
            Frame::Element("<b/>".into()),
            Frame::Open(Header::default()),
            Frame::Element("<c/>".into()),
            Frame::Close,
        ]);
        let (body, count, terminate) = session.next_request(5, &mut queue).unwrap();
        assert_eq!(
            body,
            format!("<body xmlns=\"{HTTPBIND_NS}\" rid=\"5\" sid=\"s\"><a/><b/></body>")
        );
        assert_eq!((count, terminate), (2, false));
        let (body, count, _) = session.next_request(6, &mut queue).unwrap();
        assert!(body.contains("xmpp:restart=\"true\"") && body.ends_with("/>"));
        assert_eq!(count, 1);
        let (body, count, terminate) = session.next_request(7, &mut queue).unwrap();
        assert!(body.contains("type=\"terminate\"") && body.contains("<c/>"));
        assert_eq!((count, terminate), (2, true));
        assert!(session.next_request(8, &mut queue).is_none());
    }
}
