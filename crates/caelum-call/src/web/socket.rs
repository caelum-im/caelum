// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! The WebSocket a LiveKit server takes its messages through, in the
//! browser.

use anyhow::{Context as _, Result, bail};
use tokio::sync::mpsc;
use wasm_bindgen::prelude::*;
use web_sys::{BinaryType, CloseEvent, MessageEvent, WebSocket};

use super::error;
use crate::livekit::room::address;

enum Happened {
    Open,
    Heard(Vec<u8>),
    Closed(u16, String),
}

/// Closes it when the connection is over, however that comes.
struct Socket {
    socket: WebSocket,
    _on_open: Closure<dyn FnMut()>,
    _on_message: Closure<dyn FnMut(MessageEvent)>,
    _on_close: Closure<dyn FnMut(CloseEvent)>,
}

impl Socket {
    fn open(url: &str, happens: mpsc::UnboundedSender<Happened>) -> Result<Self, JsValue> {
        let socket = WebSocket::new(url)?;
        socket.set_binary_type(BinaryType::Arraybuffer);
        let on_open = {
            let happens = happens.clone();
            Closure::<dyn FnMut()>::new(move || {
                let _ = happens.send(Happened::Open);
            })
        };
        socket.set_onopen(Some(on_open.as_ref().unchecked_ref()));
        let on_message = {
            let happens = happens.clone();
            Closure::<dyn FnMut(_)>::new(move |event: MessageEvent| {
                if let Ok(data) = event.data().dyn_into::<js_sys::ArrayBuffer>() {
                    let data = js_sys::Uint8Array::new(&data).to_vec();
                    let _ = happens.send(Happened::Heard(data));
                }
            })
        };
        socket.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
        // Every failure closes it too.
        let on_close = Closure::<dyn FnMut(_)>::new(move |event: CloseEvent| {
            let _ = happens.send(Happened::Closed(event.code(), event.reason()));
        });
        socket.set_onclose(Some(on_close.as_ref().unchecked_ref()));
        Ok(Self {
            socket,
            _on_open: on_open,
            _on_message: on_message,
            _on_close: on_close,
        })
    }
}

impl Drop for Socket {
    fn drop(&mut self) {
        self.socket.set_onopen(None);
        self.socket.set_onmessage(None);
        self.socket.set_onclose(None);
        // What was sent before still goes out.
        let _ = self.socket.close();
    }
}

/// Connects, then hands every message of the server's to `heard` until one
/// side closes it. Dropping the sender of `to_say` closes it from here.
pub async fn run(
    url: &str,
    token: &str,
    mut to_say: mpsc::UnboundedReceiver<Vec<u8>>,
    heard: impl Fn(Vec<u8>),
) -> Result<()> {
    let mut address = address(url).context("the media server's address is not one")?;
    // Browsers let pages set no headers here.
    address.query_pairs_mut().append_pair("access_token", token);
    let (sender, mut happens) = mpsc::unbounded_channel();
    let socket = Socket::open(address.as_str(), sender).map_err(error)?;
    let mut open = false;
    loop {
        tokio::select! {
            message = to_say.recv(), if open => match message {
                Some(message) => socket.socket.send_with_u8_array(&message).map_err(error)?,
                None => return Ok(()),
            },
            happened = happens.recv() => match happened {
                Some(Happened::Open) => open = true,
                Some(Happened::Heard(message)) => heard(message),
                // Browsers do not tell pages why.
                Some(Happened::Closed(..)) if !open => {
                    bail!("the media server cannot be reached, or refuses")
                }
                Some(Happened::Closed(code, why)) => {
                    bail!("the media server closed the connection ({code}) {why}")
                }
                None => return Ok(()),
            },
        }
    }
}
