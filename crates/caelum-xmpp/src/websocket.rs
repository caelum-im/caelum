// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! XMPP over WebSocket (RFC 7395).
//!
//! Each WebSocket text message holds one element: `<open/>` and `<close/>`
//! in place of the stream header and footer, or a top-level element with
//! its namespaces declared. TLS is tokio-xmpp's, so a `wss://` service
//! trusts what the other XMPP connections trust.

use std::io;
use std::time::Duration;

use reqwest::Url;
use tokio_xmpp::jid::Jid;
use tokio_xmpp::xmlstream::{PendingFeaturesRecv, StreamHeader, Timeouts, initiate_stream};

use crate::framing::{self, FOOTER, Frame, FramedIo, Header, attr, invalid};

const FRAMING_NS: &str = "urn:ietf:params:xml:ns:xmpp-framing";
const PROTOCOL: &str = "xmpp";
/// How long a clean close waits for the server's WebSocket close.
#[cfg_attr(target_family = "wasm", allow(dead_code))]
const CLOSE_TIMEOUT: Duration = Duration::from_secs(3);

/// Opens a stream as `jid` over the WebSocket service at `url` (`wss://`).
pub async fn connect(
    url: &Url,
    jid: &Jid,
    ns: &'static str,
    timeouts: Timeouts,
) -> Result<PendingFeaturesRecv<FramedIo>, tokio_xmpp::Error> {
    let (io, link) = FramedIo::new(ns);
    #[cfg(not(target_family = "wasm"))]
    native::open(url, link).await?;
    #[cfg(target_family = "wasm")]
    web::open(url, link).await?;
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

fn other(error: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> io::Error {
    io::Error::other(error)
}

/// The WebSocket message for a frame of the stream.
fn frame_text(frame: Frame) -> String {
    match frame {
        Frame::Open(header) => format!("<open xmlns=\"{FRAMING_NS}\"{}/>", header.attributes()),
        Frame::Element(element) => element,
        Frame::Close => format!("<close xmlns=\"{FRAMING_NS}\"/>"),
    }
}

/// A WebSocket over tokio-xmpp's TLS, on native platforms.
#[cfg(not(target_family = "wasm"))]
mod native {
    use futures_util::{SinkExt as _, StreamExt as _};
    use reqwest::Url;
    use tokio::io::{AsyncRead, AsyncWrite};
    use tokio::net::TcpStream;
    use tokio_tungstenite::WebSocketStream;
    use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;
    use tokio_tungstenite::tungstenite::http::HeaderValue;
    use tokio_tungstenite::tungstenite::{self, Message};
    use tokio_xmpp::connect::DnsConfig;
    use tokio_xmpp::connect::tls_common::establish_tls_connection;

    use super::{CLOSE_TIMEOUT, PROTOCOL, frame_text, other, translate};
    use crate::framing::{Frame, Link, invalid};

    /// Connects to the service and starts carrying `link`'s frames.
    pub async fn open(url: &Url, link: Link) -> Result<(), tokio_xmpp::Error> {
        let port = url
            .port_or_known_default()
            .ok_or_else(|| invalid("no port"))?;
        let (tcp, name) = match url.host() {
            Some(url::Host::Domain(host)) => (
                DnsConfig::no_srv(host, port).resolve().await?,
                host.to_owned(),
            ),
            Some(url::Host::Ipv4(ip)) => (TcpStream::connect((ip, port)).await?, ip.to_string()),
            Some(url::Host::Ipv6(ip)) => (TcpStream::connect((ip, port)).await?, ip.to_string()),
            None => return Err(invalid("no host").into()),
        };
        // Unlike XMPP's own TLS, the certificate is the service's host's.
        let (tls, _) = establish_tls_connection(tcp, &name).await?;
        let mut request = url.as_str().into_client_request().map_err(other)?;
        request
            .headers_mut()
            .insert("Sec-WebSocket-Protocol", HeaderValue::from_static(PROTOCOL));
        let (ws, response) = tokio_tungstenite::client_async(request, tls)
            .await
            .map_err(other)?;
        if response
            .headers()
            .get("Sec-WebSocket-Protocol")
            .is_none_or(|p| p != PROTOCOL)
        {
            return Err(other("the WebSocket service does not speak XMPP").into());
        }
        tokio::spawn(run(ws, link));
        Ok(())
    }

    /// Carries frames between the WebSocket and the stream until either ends.
    async fn run<S: AsyncRead + AsyncWrite + Unpin>(mut ws: WebSocketStream<S>, mut link: Link) {
        let mut closing = false;
        loop {
            tokio::select! {
                frame = link.frames.recv() => {
                    let Some(frame) = frame else {
                        // Without a <close/> the stream is left for the server
                        // to resume (hibernation): drop the connection as is.
                        if closing {
                            let _ = tokio::time::timeout(CLOSE_TIMEOUT, ws.close(None)).await;
                        }
                        return;
                    };
                    closing |= matches!(frame, Frame::Close);
                    if let Err(e) = ws.send(Message::text(frame_text(frame))).await {
                        link.fail(other(e));
                        return;
                    }
                    link.sent(1);
                }
                message = ws.next() => match message {
                    Some(Ok(Message::Text(text))) => match translate(&text, link.ns) {
                        Ok(stream) => link.deliver(stream),
                        Err(e) => {
                            link.fail(e);
                            return;
                        }
                    },
                    Some(Ok(Message::Binary(_))) => {
                        link.fail(invalid("binary WebSocket message"));
                        return;
                    }
                    // Pings are answered by tungstenite.
                    Some(Ok(Message::Ping(_) | Message::Pong(_) | Message::Frame(_))) => {}
                    Some(Ok(Message::Close(_))) | None => {
                        // Sends tungstenite's reply to the close, then ends the
                        // stream tokio-xmpp reads.
                        let _ = tokio::time::timeout(CLOSE_TIMEOUT, ws.flush()).await;
                        return;
                    }
                    Some(Err(tungstenite::Error::ConnectionClosed)) => return,
                    Some(Err(e)) => {
                        link.fail(other(e));
                        return;
                    }
                },
            }
        }
    }
}

/// The browser's WebSocket, which does the TLS itself.
#[cfg(target_family = "wasm")]
mod web {
    use std::io;

    use reqwest::Url;
    use tokio::sync::{mpsc, oneshot};
    use wasm_bindgen::JsCast as _;
    use wasm_bindgen::closure::Closure;
    use web_sys::{CloseEvent, MessageEvent, WebSocket};

    use super::{PROTOCOL, frame_text, other, translate};
    use crate::framing::{Link, invalid};

    enum Event {
        Open,
        Text(String),
        Binary,
        Error,
        Closed(u16, String),
    }

    /// Connects to the service and starts carrying `link`'s frames. The
    /// socket lives in a task of its own, as the browser's objects cannot
    /// leave its thread and the stream's futures must be `Send`.
    pub async fn open(url: &Url, link: Link) -> Result<(), tokio_xmpp::Error> {
        let (opened_tx, opened) = oneshot::channel();
        caelum_core::rt::spawn(run(url.to_string(), link, opened_tx));
        match opened.await {
            Ok(result) => Ok(result?),
            Err(_) => Err(other("the WebSocket closed").into()),
        }
    }

    fn js_error(value: wasm_bindgen::JsValue) -> io::Error {
        other(
            value
                .as_string()
                .or_else(|| {
                    value
                        .dyn_ref::<js_sys::Error>()
                        .map(|e| String::from(e.message()))
                })
                .unwrap_or_else(|| format!("{value:?}")),
        )
    }

    async fn run(url: String, mut link: Link, opened: oneshot::Sender<io::Result<()>>) {
        let ws = match WebSocket::new_with_str(&url, PROTOCOL) {
            Ok(ws) => ws,
            Err(e) => {
                let _ = opened.send(Err(js_error(e)));
                return;
            }
        };
        let (events_tx, mut events) = mpsc::unbounded_channel();
        let tx = events_tx.clone();
        let on_open = Closure::<dyn FnMut()>::new(move || {
            let _ = tx.send(Event::Open);
        });
        let tx = events_tx.clone();
        let on_message = Closure::<dyn FnMut(MessageEvent)>::new(move |event: MessageEvent| {
            let _ = tx.send(match event.data().as_string() {
                Some(text) => Event::Text(text),
                None => Event::Binary,
            });
        });
        let tx = events_tx.clone();
        let on_error = Closure::<dyn FnMut()>::new(move || {
            let _ = tx.send(Event::Error);
        });
        let on_close = Closure::<dyn FnMut(CloseEvent)>::new(move |event: CloseEvent| {
            let _ = events_tx.send(Event::Closed(event.code(), event.reason()));
        });
        ws.set_onopen(Some(on_open.as_ref().unchecked_ref()));
        ws.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
        ws.set_onerror(Some(on_error.as_ref().unchecked_ref()));
        ws.set_onclose(Some(on_close.as_ref().unchecked_ref()));

        let opening = loop {
            match events.recv().await {
                Some(Event::Open) if ws.protocol() == PROTOCOL => break Ok(()),
                Some(Event::Open) => {
                    break Err(other("the WebSocket service does not speak XMPP"));
                }
                // The browser tells scripts no more than that it failed.
                Some(Event::Error) => {
                    break Err(other(format!("cannot connect to {url}")));
                }
                Some(Event::Closed(code, reason)) => {
                    break Err(other(format!(
                        "{url} closed the connection ({code}{}{reason})",
                        if reason.is_empty() { "" } else { ": " }
                    )));
                }
                Some(Event::Text(_) | Event::Binary) => {}
                None => break Err(other("the WebSocket closed")),
            }
        };
        let failed = opening.is_err();
        let _ = opened.send(opening);
        if !failed {
            carry(&ws, &mut link, &mut events).await;
        }
        ws.set_onopen(None);
        ws.set_onmessage(None);
        ws.set_onerror(None);
        ws.set_onclose(None);
        let _ = ws.close();
    }

    /// Carries frames between the WebSocket and the stream until either
    /// ends. Unlike the native transport, the browser cannot leave a
    /// stream for the server to resume without closing it: the socket
    /// always closes, with or without a `<close/>` before.
    async fn carry(ws: &WebSocket, link: &mut Link, events: &mut mpsc::UnboundedReceiver<Event>) {
        loop {
            tokio::select! {
                frame = link.frames.recv() => {
                    let Some(frame) = frame else { return };
                    if let Err(e) = ws.send_with_str(&frame_text(frame)) {
                        link.fail(js_error(e));
                        return;
                    }
                    link.sent(1);
                }
                event = events.recv() => match event {
                    Some(Event::Text(text)) => match translate(&text, link.ns) {
                        Ok(stream) => link.deliver(stream),
                        Err(e) => {
                            link.fail(e);
                            return;
                        }
                    },
                    Some(Event::Binary) => {
                        link.fail(invalid("binary WebSocket message"));
                        return;
                    }
                    Some(Event::Error) => {
                        link.fail(other("the WebSocket connection failed"));
                        return;
                    }
                    Some(Event::Open) => {}
                    Some(Event::Closed(..)) | None => return,
                },
            }
        }
    }
}

/// What tokio-xmpp reads for a message from the server.
fn translate(text: &str, ns: &str) -> io::Result<String> {
    if text.trim().is_empty() {
        return Ok(String::new());
    }
    let (name, attrs) = framing::first_tag(text)?;
    if attr(&attrs, "xmlns") != Some(FRAMING_NS) {
        // A stanza or other top-level element, with its own namespaces. An
        // XML declaration in front of it would end the stream.
        let start = text.find(&format!("<{name}")).unwrap_or(0);
        return Ok(text[start..].to_owned());
    }
    match name.as_str() {
        "open" => Ok(framing::stream_header(ns, &Header::from_attrs(&attrs))),
        "close" => match attr(&attrs, "see-other-uri") {
            Some(uri) => Err(other(format!(
                "the server moved its WebSocket service to {uri}; enter that as the server"
            ))),
            None => Ok(FOOTER.to_owned()),
        },
        _ => Err(invalid("unknown WebSocket framing element")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn translates_framing() {
        let open = "<open xmlns='urn:ietf:params:xml:ns:xmpp-framing' from='example.org' \
                    id='i1' version='1.0' xml:lang='en'/>";
        assert_eq!(
            translate(open, "jabber:client").unwrap(),
            format!(
                "<stream:stream xmlns=\"jabber:client\" xmlns:stream=\"{}\" from=\"example.org\" \
                 id=\"i1\" version=\"1.0\" xml:lang=\"en\">",
                framing::STREAM_NS
            )
        );
        assert_eq!(
            translate(
                "<close xmlns='urn:ietf:params:xml:ns:xmpp-framing'/>",
                "jabber:client"
            )
            .unwrap(),
            FOOTER
        );
        assert!(
            translate(
                "<close xmlns='urn:ietf:params:xml:ns:xmpp-framing' see-other-uri='wss://x/'/>",
                "jabber:client"
            )
            .is_err()
        );
        assert_eq!(
            translate(
                "<?xml version='1.0'?><message xmlns='jabber:client'/>",
                "jabber:client"
            )
            .unwrap(),
            "<message xmlns='jabber:client'/>"
        );
        assert_eq!(translate(" ", "jabber:client").unwrap(), "");
    }
}
