// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! The WebSocket a LiveKit server takes its messages through.

use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use futures_util::{SinkExt as _, StreamExt as _};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::http::header::AUTHORIZATION;
use tokio_tungstenite::tungstenite::{Error, Message};

use super::room::address;
use crate::tls;

const WITHIN: Duration = Duration::from_secs(15);

/// Connects, then hands every message of the server's to `heard` until one
/// side closes it. Dropping the sender of `to_say` closes it from here.
pub async fn run(
    url: &str,
    token: &str,
    to_say: mpsc::UnboundedReceiver<Vec<u8>>,
    heard: impl Fn(Vec<u8>),
) -> Result<()> {
    let address = address(url).context("the media server's address is not one")?;
    let host = address
        .host_str()
        .context("the media server's address names no host")?
        .trim_matches(['[', ']'])
        .to_owned();
    let port = address
        .port_or_known_default()
        .context("the media server's address names no port")?;
    let mut request = address.as_str().into_client_request()?;
    // Not in the address, which servers write to their logs.
    let mut value = HeaderValue::from_str(&format!("Bearer {token}"))?;
    value.set_sensitive(true);
    request.headers_mut().insert(AUTHORIZATION, value);
    let connect = async {
        let stream = TcpStream::connect((host.as_str(), port)).await?;
        stream.set_nodelay(true)?;
        anyhow::Ok(stream)
    };
    let stream = tokio::time::timeout(WITHIN, connect)
        .await
        .context("the media server does not answer")??;
    if address.scheme() == "wss" {
        let stream = tokio::time::timeout(WITHIN, tls::connect(&host, stream))
            .await
            .context("the media server does not answer")??;
        carry(request, stream, to_say, heard).await
    } else {
        carry(request, stream, to_say, heard).await
    }
}

async fn carry(
    request: tokio_tungstenite::tungstenite::handshake::client::Request,
    stream: impl AsyncRead + AsyncWrite + Unpin,
    mut to_say: mpsc::UnboundedReceiver<Vec<u8>>,
    heard: impl Fn(Vec<u8>),
) -> Result<()> {
    let greeting = tokio_tungstenite::client_async(request, stream);
    let (mut socket, _) = tokio::time::timeout(WITHIN, greeting)
        .await
        .context("the media server does not answer")?
        .map_err(|e| match e {
            Error::Http(response) => {
                let body = response.body().as_deref().unwrap_or_default();
                anyhow!(
                    "the media server refuses ({}): {}",
                    response.status(),
                    String::from_utf8_lossy(body).trim()
                )
            }
            e => e.into(),
        })?;
    loop {
        tokio::select! {
            message = to_say.recv() => match message {
                Some(message) => socket.send(Message::Binary(message.into())).await?,
                None => {
                    // It said goodbye already.
                    let _ = tokio::time::timeout(Duration::from_secs(1), socket.close(None)).await;
                    return Ok(());
                }
            },
            message = socket.next() => match message {
                Some(Ok(Message::Binary(message))) => heard(message.into()),
                Some(Ok(Message::Close(_))) | None => bail!("the media server closed the connection"),
                Some(Ok(_)) => {}
                Some(Err(e)) => return Err(e.into()),
            },
        }
    }
}
