// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! What calls need of the page: the ring, and that nobody closes the tab
//! with a call in it by accident. The browser itself does the rest.

use std::cell::RefCell;
use std::rc::Rc;

use caelum_call::Devices;
use caelum_ui::{CallDevice, InCall};
use wasm_bindgen::JsCast as _;
use wasm_bindgen::prelude::*;
use web_sys::{AudioBufferSourceNode, AudioContext, BeforeUnloadEvent};

use crate::files::describe;

/// How many samples a second the ring has.
const RATE: f32 = 48_000.;

/// The device, if the browser knows WebRTC.
pub fn device() -> Option<Rc<dyn CallDevice>> {
    let there = js_sys::Reflect::has(&js_sys::global(), &"RTCPeerConnection".into());
    there
        .unwrap_or(false)
        .then(|| Rc::new(WebCalls::default()) as Rc<dyn CallDevice>)
}

#[derive(Default)]
struct WebCalls {
    ringing: RefCell<Option<Ringing>>,
    /// Asks before the tab closes, during a call.
    guard: RefCell<Option<Guard>>,
}

struct Ringing {
    context: AudioContext,
    _source: AudioBufferSourceNode,
}

impl Ringing {
    fn start() -> Result<Self, JsValue> {
        let context = AudioContext::new()?;
        let samples = caelum_call::ring::round();
        let round = context.create_buffer(1, samples.len() as u32, RATE)?;
        round.copy_to_channel(&samples, 0)?;
        let source = context.create_buffer_source()?;
        source.set_buffer(Some(&round));
        source.set_loop(true);
        source.connect_with_audio_node(&context.destination())?;
        // Silent until the user did something on the page, which browsers
        // want first.
        source.start()?;
        Ok(Self {
            context,
            _source: source,
        })
    }
}

impl Drop for Ringing {
    fn drop(&mut self) {
        let _ = self.context.close();
    }
}

struct Guard(Closure<dyn FnMut(BeforeUnloadEvent)>);

impl Guard {
    fn start() -> Option<Self> {
        let ask = Closure::<dyn FnMut(_)>::new(|event: BeforeUnloadEvent| event.prevent_default());
        web_sys::window()?
            .add_event_listener_with_callback("beforeunload", ask.as_ref().unchecked_ref())
            .ok()?;
        Some(Self(ask))
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        if let Some(window) = web_sys::window() {
            let ask = self.0.as_ref().unchecked_ref();
            let _ = window.remove_event_listener_with_callback("beforeunload", ask);
        }
    }
}

impl CallDevice for WebCalls {
    fn devices(&self) -> Devices {
        Devices
    }

    fn ring(&self, on: bool) {
        let mut ringing = self.ringing.borrow_mut();
        if !on {
            ringing.take();
        } else if ringing.is_none() {
            *ringing = Ringing::start()
                .inspect_err(|e| log::warn!("cannot ring: {}", describe(e.clone())))
                .ok();
        }
    }

    fn in_call(&self, call: Option<InCall>) {
        let mut guard = self.guard.borrow_mut();
        if call.is_none() {
            guard.take();
        } else if guard.is_none() {
            *guard = Guard::start();
        }
    }
}
