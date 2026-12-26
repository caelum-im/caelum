// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Scanning QR codes with the camera, in a layer over the page (`#camera` in
//! `index.html`): GPUI draws the page itself on one canvas.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use caelum_ui::QrScanner;
use wasm_bindgen::JsCast as _;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::{JsFuture, spawn_local};
use web_sys::{
    CanvasRenderingContext2d, Document, HtmlCanvasElement, HtmlElement, HtmlVideoElement,
    KeyboardEvent, MediaDeviceInfo, MediaDeviceKind, MediaDevices, MediaStream,
    MediaStreamConstraints, MediaStreamTrack,
};

use crate::files::describe;

/// How long between two looks at what the camera sees: reading a picture
/// takes the page's only thread.
const LOOK: Duration = Duration::from_millis(200);
/// The longest side of a picture looked at.
const LARGEST: f64 = 1280.;
/// `HTMLMediaElement.HAVE_CURRENT_DATA`: there is a picture.
const HAVE_CURRENT_DATA: u16 = 2;

type Sender = async_channel::Sender<Option<Vec<u8>>>;

/// The scanner, if this device has a camera that the page may ask for.
/// Browsers give pages one only over HTTPS or from this machine.
pub async fn scanner() -> Option<QrScanner> {
    let devices = devices()?;
    let found = JsFuture::from(devices.enumerate_devices().ok()?)
        .await
        .ok()?;
    js_sys::Array::from(&found)
        .iter()
        .filter_map(|device| device.dyn_into::<MediaDeviceInfo>().ok())
        .find(|device| device.kind() == MediaDeviceKind::Videoinput)?;
    let (sender, scanned) = async_channel::unbounded();
    Some(QrScanner {
        open: Arc::new(move || {
            Layer::open(sender.clone()).map_err(|e| {
                log::warn!("opening the camera: {}", describe(e));
                "The camera does not open.".to_owned()
            })
        }),
        scanned,
        view: None,
        is_there: None,
    })
}

fn devices() -> Option<MediaDevices> {
    let navigator = web_sys::window()?.navigator();
    // Missing on pages that are not secure.
    if js_sys::Reflect::get(&navigator, &"mediaDevices".into())
        .is_ok_and(|devices| devices.is_undefined())
    {
        return None;
    }
    navigator.media_devices().ok()
}

/// The layer with the camera's picture, while it is open.
struct Layer {
    root: HtmlElement,
    text: HtmlElement,
    video: HtmlVideoElement,
    stop: HtmlElement,
    /// What had the keyboard before.
    before: Option<HtmlElement>,
    stream: RefCell<Option<MediaStream>>,
    /// Gone once the one answer is given.
    sender: Cell<Option<Sender>>,
}

impl Layer {
    fn open(sender: Sender) -> Result<(), JsValue> {
        let document = web_sys::window()
            .and_then(|w| w.document())
            .ok_or("no document")?;
        let root: HtmlElement = find(&document, "#camera")?;
        let layer = Rc::new(Self {
            text: find(&document, "#camera p")?,
            video: find(&document, "#camera video")?,
            stop: find(&document, "#camera button")?,
            before: document.active_element().and_then(|e| e.dyn_into().ok()),
            stream: RefCell::default(),
            sender: Cell::new(Some(sender)),
            root,
        });
        layer.text.set_text_content(Some("Starting the camera…"));
        layer.root.set_hidden(false);
        layer.video.set_hidden(true);
        layer.listen();
        let _ = layer.stop.focus();
        spawn_local(async move {
            if let Err(e) = layer.scan().await {
                log::warn!("the camera: {}", describe(e.clone()));
                layer.text.set_text_content(Some(problem(&e)));
                layer.video.set_hidden(true);
            }
        });
        Ok(())
    }

    /// Closes at the button and the Escape key, and keeps the other keys
    /// from the page behind.
    fn listen(self: &Rc<Self>) {
        let layer = self.clone();
        let on_click = Closure::<dyn FnMut()>::new(move || layer.close(None));
        // The browser lets go of it, and with it of the layer, some time
        // after it closes.
        let on_click = on_click.into_js_value();
        self.stop.set_onclick(Some(on_click.unchecked_ref()));
        let layer = self.clone();
        let on_key = Closure::<dyn FnMut(_)>::new(move |event: KeyboardEvent| {
            event.stop_propagation();
            match event.key().as_str() {
                "Escape" => layer.close(None),
                // The button is all there is to go to.
                "Tab" => event.prevent_default(),
                _ => {}
            }
        });
        let on_key = on_key.into_js_value();
        self.root.set_onkeydown(Some(on_key.unchecked_ref()));
    }

    async fn scan(&self) -> Result<(), JsValue> {
        let devices = devices().ok_or("no cameras here")?;
        // The one at the back of a phone.
        let wanted = js_sys::Object::new();
        js_sys::Reflect::set(&wanted, &"facingMode".into(), &"environment".into())?;
        // Enough for the fine codes that carry keys.
        for (side, length) in [("width", 1280), ("height", 720)] {
            let ideal = js_sys::Object::new();
            js_sys::Reflect::set(&ideal, &"ideal".into(), &length.into())?;
            js_sys::Reflect::set(&wanted, &side.into(), &ideal)?;
        }
        let constraints = MediaStreamConstraints::new();
        constraints.set_video(&wanted);
        let stream: MediaStream =
            JsFuture::from(devices.get_user_media_with_constraints(&constraints)?)
                .await?
                .dyn_into()?;
        if self.is_closed() {
            // The user left while the browser asked them.
            end(&stream);
            return Ok(());
        }
        self.video.set_src_object(Some(&stream));
        self.stream.replace(Some(stream));
        JsFuture::from(self.video.play()?).await?;
        self.video.set_hidden(false);
        self.text
            .set_text_content(Some("Point the camera at the code on your other device."));

        let document = web_sys::window()
            .and_then(|w| w.document())
            .ok_or("no document")?;
        let canvas: HtmlCanvasElement = document.create_element("canvas")?.dyn_into()?;
        let options = js_sys::Object::new();
        js_sys::Reflect::set(&options, &"willReadFrequently".into(), &true.into())?;
        let context: CanvasRenderingContext2d = canvas
            .get_context_with_context_options("2d", &options)?
            .ok_or("no canvas")?
            .dyn_into()?;
        while !self.is_closed() {
            if self.video.ready_state() >= HAVE_CURRENT_DATA
                && let Some(code) = self.look(&canvas, &context)?
            {
                self.close(Some(code));
                return Ok(());
            }
            caelum_core::rt::time::sleep(LOOK).await;
        }
        Ok(())
    }

    /// The code the camera sees now, if any.
    fn look(
        &self,
        canvas: &HtmlCanvasElement,
        context: &CanvasRenderingContext2d,
    ) -> Result<Option<Vec<u8>>, JsValue> {
        let (w, h) = (
            f64::from(self.video.video_width()),
            f64::from(self.video.video_height()),
        );
        if w < 1. || h < 1. {
            return Ok(None);
        }
        let by = (w.max(h) / LARGEST).max(1.);
        let (width, height) = ((w / by).round().max(1.), (h / by).round().max(1.));
        if (canvas.width(), canvas.height()) != (width as u32, height as u32) {
            canvas.set_width(width as u32);
            canvas.set_height(height as u32);
        }
        context.draw_image_with_html_video_element_and_dw_and_dh(
            &self.video,
            0.,
            0.,
            width,
            height,
        )?;
        let rgba = context.get_image_data(0., 0., width, height)?.data().0;
        let luma: Vec<u8> = rgba
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&[r, g, b, _]| {
                ((u32::from(r) * 77 + u32::from(g) * 150 + u32::from(b) * 29) >> 8) as u8
            })
            .collect();
        let width = width as usize;
        Ok(caelum_image::qr::read(&luma, width, height as usize, width))
    }

    fn is_closed(&self) -> bool {
        let sender = self.sender.take();
        let closed = sender.is_none();
        self.sender.set(sender);
        closed
    }

    /// Gives the answer, once, and lets go of the camera.
    fn close(&self, code: Option<Vec<u8>>) {
        let Some(sender) = self.sender.take() else {
            return;
        };
        if let Some(stream) = self.stream.take() {
            end(&stream);
        }
        self.video.set_src_object(None);
        self.root.set_hidden(true);
        if let Some(before) = &self.before {
            let _ = before.focus();
        }
        let _ = sender.try_send(code);
        self.stop.set_onclick(None);
        self.root.set_onkeydown(None);
    }
}

fn find<T: JsCast>(document: &Document, what: &str) -> Result<T, JsValue> {
    let found = document.query_selector(what)?;
    found
        .and_then(|element| element.dyn_into().ok())
        .ok_or_else(|| format!("no {what} in the page").into())
}

/// Turns the camera off.
fn end(stream: &MediaStream) {
    for track in stream.get_tracks().iter() {
        if let Ok(track) = track.dyn_into::<MediaStreamTrack>() {
            track.stop();
        }
    }
}

/// What to tell the user about a camera that gives no picture, by the name
/// of the browser's error.
fn problem(error: &JsValue) -> &'static str {
    let name = js_sys::Reflect::get(error, &"name".into())
        .ok()
        .and_then(|name| name.as_string());
    match name.as_deref() {
        Some("NotAllowedError") => {
            "This page may not use the camera. Allow it in the browser’s settings."
        }
        Some("NotFoundError" | "OverconstrainedError") => "This device has no camera.",
        Some("NotReadableError" | "AbortError") => {
            "The camera does not start. Another app may be using it."
        }
        _ => "The camera does not start.",
    }
}
