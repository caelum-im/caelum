//! XMPP over WebSocket (RFC 7395).
//!
//! Each WebSocket text message holds one element: `<open/>` and `<close/>`
//! in place of the stream header and footer, or a top-level element with
//! its namespaces declared. TLS is tokio-xmpp's, so a `wss://` service
//! trusts what the other XMPP connections trust.

use std::io;
use std::time::Duration;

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
use tokio_xmpp::jid::Jid;
use tokio_xmpp::xmlstream::{PendingFeaturesRecv, StreamHeader, Timeouts, initiate_stream};

use crate::framing::{self, FOOTER, Frame, FramedIo, Header, Link, attr, invalid};

const FRAMING_NS: &str = "urn:ietf:params:xml:ns:xmpp-framing";
const PROTOCOL: &str = "xmpp";
/// How long a clean close waits for the server's WebSocket close.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(3);

/// Opens a stream as `jid` over the WebSocket service at `url` (`wss://`).
pub async fn connect(
    url: &Url,
    jid: &Jid,
    ns: &'static str,
    timeouts: Timeouts,
) -> Result<PendingFeaturesRecv<FramedIo>, tokio_xmpp::Error> {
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
    let (io, link) = FramedIo::new(ns);
    tokio::spawn(run(ws, link));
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
                let text = match frame {
                    Frame::Open(header) => {
                        format!("<open xmlns=\"{FRAMING_NS}\"{}/>", header.attributes())
                    }
                    Frame::Element(element) => element,
                    Frame::Close => {
                        closing = true;
                        format!("<close xmlns=\"{FRAMING_NS}\"/>")
                    }
                };
                if let Err(e) = ws.send(Message::text(text)).await {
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
