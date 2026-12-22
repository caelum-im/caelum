# tokio-xmpp 6.0.0, patched for Anemo

Upstream: <https://gitlab.com/xmpp-rs/xmpp-rs> (`tokio-xmpp`, MPL-2.0; each
file keeps its license header). The workspace uses this copy through
`[patch.crates-io]`.
Every change is in `patches/tokio-xmpp.patch`, which `scripts/vendor.py` checks and
applies.

Anemo keeps an XMPP session open on the server while it isn't running,
so the server can wake it with a push for every message, group chats
included, without the rooms being left and joined again. The stanza stream
gets four small changes for this, and TLS a fifth, each marked "Anemo
patch" in the source:

- `StreamEvent::Reset` carries the stream's XEP-0198 id when the server lets
  it be resumed.
- `StanzaStream::new_c2s_resuming` starts by resuming a stream that an
  earlier process left, from that id and the number of stanzas it handled
  (`Resumption`). Since the stanzas that process sent are gone, whatever
  count the server reports is accepted.
- `StanzaStream::hibernate` writes out what is queued, then drops the
  connection without closing the stream. The server keeps the session for
  resumption and sends pushes for what arrives meanwhile.
- `StanzaStream::set_inactive` sends XEP-0352 `<active/>` or `<inactive/>`
  if the server supports it, again after every new or resumed stream.
  Hibernation always sends `<inactive/>` first, so the server holds back
  presence updates instead of waking the device for each one.
- `connect::tls_common::set_client_config` sets the TLS configuration of
  every connection in the process. Anemo sets one with the platform's
  certificate verifier (`rustls-platform-verifier`), which on Android asks
  the system's trust store; the crate itself only offers bundled or
  file-based root certificates.

Two more changes let Anemo connect over WebSocket and BOSH, and resume
streams reliably on any transport:

- `PendingFeaturesRecv::box_stream` boxes the transport of a stream being
  negotiated, so one connector can return TCP, WebSocket and BOSH
  streams as one type.
- `XmppStreamElement::SmFailed` reads XEP-0198 `<failed/>` without `h`.
  xmpp-parsers 0.23 requires the attribute, but ejabberd leaves it out
  when it no longer has the session; the parse error broke the stream,
  and each new connection tried to resume again.

One more lets the crate run in the browser (`wasm32-unknown-unknown`),
where Anemo connects over WebSocket or BOSH:

- `rt.rs` gives the crate its tasks and timers: tokio's on native
  platforms, and in the browser `wasm-bindgen-futures` tasks and
  `wasmtimer` timers, as tokio has neither there. The stream code calls
  `crate::rt` instead of `tokio::spawn` and `tokio::time`. tokio's `net`,
  `time` and `rt-multi-thread` features, and the TCP and DNS connectors in
  `connect/dns.rs`, are left out of browser builds.

One more stops two connections on one resource from pushing each other
off the server without end:

- A stream error the server sends ends the connection with that error
  (`StreamEvent::Error`, `Event::Disconnected(Error::StreamError)` from
  `Client`), instead of being answered with an `unsupported-stanza-type`
  error of our own and reconnected after silently. After a `conflict` the
  stream does not reconnect: it fails what is sent until it is closed.

The changes touch `stanzastream/{mod,worker,connected,queue,stream_management}.rs`,
`stanzastream/negotiation.rs`, `client/{mod,worker}.rs`, `xmlstream/{mod,xmpp,initiator,common}.rs`,
`connect/{tls_common,dns}.rs`, `lib.rs`, the new `rt.rs` and `Cargo.toml`. Drop the patch once upstream
can do all of this.
