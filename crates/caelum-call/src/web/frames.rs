// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! The encryption of each frame of a group call, which a worker
//! (`frames.js`) does between the browser's encoders and its network.

use js_sys::{Array, Object, Reflect, Uint8Array};
use wasm_bindgen::prelude::*;
use web_sys::{Blob, BlobPropertyBag, RtcRtpReceiver, RtcRtpSender, Worker};

use crate::{CallKey, Kind};

/// The worker, with the keys of a call.
pub struct Frames(Worker);

fn object<const N: usize>(fields: [(&str, JsValue); N]) -> Object {
    let object = Object::new();
    for (name, value) in fields {
        // It takes any on a plain object.
        let _ = Reflect::set(&object, &name.into(), &value);
    }
    object
}

/// Whether workers can be given frames as the standard says, and not only
/// as Chromium did before.
fn standard() -> bool {
    Reflect::has(&js_sys::global(), &"RTCRtpScriptTransform".into()).unwrap_or(false)
}

/// Whether this browser hands frames out at all.
fn supported() -> bool {
    let earlier = || {
        let sender = Reflect::get(&js_sys::global(), &"RTCRtpSender".into())?;
        let prototype = Reflect::get(&sender, &"prototype".into())?;
        Reflect::has(&prototype, &"createEncodedStreams".into())
    };
    standard() || earlier().unwrap_or(false)
}

/// Has a connection hand out its frames, which some browsers want to know
/// before it is made.
pub fn prepare(configuration: &web_sys::RtcConfiguration) {
    if !standard() {
        let name = "encodedInsertableStreams".into();
        let _ = Reflect::set(configuration, &name, &true.into());
    }
}

impl Frames {
    /// None if this browser cannot do it.
    pub fn start() -> Result<Option<Self>, JsValue> {
        if !supported() {
            return Ok(None);
        }
        let kind = BlobPropertyBag::new();
        kind.set_type("text/javascript");
        let script = Array::of1(&include_str!("frames.js").into());
        let script = Blob::new_with_str_sequence_and_options(&script, &kind)?;
        let url = web_sys::Url::create_object_url_with_blob(&script)?;
        let worker = Worker::new(&url);
        // The worker has it from here on.
        let _ = web_sys::Url::revoke_object_url(&url);
        Ok(Some(Self(worker?)))
    }

    fn tell(&self, what: &str, content: Object) {
        if let Err(e) = self.0.post_message(&object([(what, content.into())])) {
            log::error!("call: the encryption: {}", super::describe(&e));
        }
    }

    pub fn set_key(&self, key: &CallKey) {
        let whose = match key.own {
            true => JsValue::NULL,
            false => key.identity.as_str().into(),
        };
        let secret = Uint8Array::from(&key.key[..]);
        self.tell(
            "key",
            object([
                ("identity", whose),
                ("index", key.index.into()),
                ("secret", secret.into()),
            ]),
        );
    }

    /// Who sends what comes in the pipe `id`. Frames that end with
    /// `injected` are the server's.
    pub fn set_sender(&self, id: &str, identity: Option<&str>, injected: &[u8]) {
        self.tell(
            "track",
            object([
                ("id", id.into()),
                ("identity", identity.map_or(JsValue::NULL, JsValue::from)),
                ("injected", Uint8Array::from(injected).into()),
            ]),
        );
    }

    /// Encrypts what `sender` sends. Nothing goes out before there is a key.
    pub fn lock(&self, sender: &RtcRtpSender, kind: Kind) -> Result<(), JsValue> {
        self.give(sender, options(None, kind))
    }

    /// Decrypts what `receiver` receives, once [`Self::set_sender`] said
    /// whose it is.
    pub fn unlock(&self, receiver: &RtcRtpReceiver, kind: Kind, id: &str) -> Result<(), JsValue> {
        self.give(receiver, options(Some(id), kind))
    }

    /// Has the worker change the frames that go through `of`.
    fn give(&self, of: &JsValue, options: Object) -> Result<(), JsValue> {
        if !standard() {
            return self.pipe(of, options);
        }
        let transform = Reflect::get(&js_sys::global(), &"RTCRtpScriptTransform".into())?;
        let transform: js_sys::Function = transform.dyn_into()?;
        let transform = Reflect::construct(&transform, &Array::of2(&self.0, &options))?;
        Reflect::set(of, &"transform".into(), &transform)?;
        Ok(())
    }

    /// As Chromium did it before there was a standard.
    fn pipe(&self, of: &JsValue, options: Object) -> Result<(), JsValue> {
        let create: js_sys::Function =
            Reflect::get(of, &"createEncodedStreams".into())?.dyn_into()?;
        let streams = create.call0(of)?;
        let readable = Reflect::get(&streams, &"readable".into())?;
        let writable = Reflect::get(&streams, &"writable".into())?;
        let moved = Array::of2(&readable, &writable);
        let pipe = object([
            ("readable", readable),
            ("writable", writable),
            ("options", options.into()),
        ]);
        self.0
            .post_message_with_transfer(&object([("pipe", pipe.into())]), &moved)
    }
}

fn options(id: Option<&str>, kind: Kind) -> Object {
    let kind = match kind {
        Kind::Audio => "audio",
        Kind::Video => "video",
    };
    object([
        ("id", id.map_or(JsValue::NULL, JsValue::from)),
        ("kind", kind.into()),
    ])
}

impl Drop for Frames {
    fn drop(&mut self) {
        self.0.terminate();
    }
}
