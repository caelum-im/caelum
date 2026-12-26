// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! The pictures of someone in a call: a `<video>` element that is never put
//! into the page. GPUI draws the page, on one canvas, so the pictures are
//! drawn to a second one and read back, as the UI takes them.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

use wasm_bindgen::prelude::*;
use web_sys::{
    CanvasRenderingContext2d, HtmlCanvasElement, HtmlVideoElement, MediaStream, MediaStreamTrack,
};

use super::{describe, media};
use crate::view::Picture;

/// The longest side of a picture read back: the page's only thread does.
const LARGEST: f64 = 960.;
/// The most pictures a second where the browser does not say when there is
/// a new one.
const RATE: f64 = 30.;
/// `HTMLMediaElement.HAVE_CURRENT_DATA`: there is a picture to show.
const HAVE_CURRENT_DATA: u16 = 2;

/// The latest picture of someone. The UI takes it whenever it draws, so what
/// it is too slow for is never read back.
#[derive(Default)]
pub struct View(RefCell<Option<Player>>);

impl View {
    pub fn new() -> Arc<Self> {
        Arc::default()
    }

    /// The latest picture, if there is one that was not taken yet.
    pub fn take(&self) -> Option<Picture> {
        self.0.borrow().as_ref()?.take()
    }

    /// Shows this track from now on, or nothing.
    pub(super) fn show(&self, track: Option<&MediaStreamTrack>) {
        let player = track.and_then(|track| {
            Player::new(track)
                .inspect_err(|e| log::error!("call: cannot show pictures: {}", describe(e)))
                .ok()
        });
        self.0.replace(player);
    }
}

type Callback = Closure<dyn FnMut()>;

struct Player {
    video: HtmlVideoElement,
    canvas: HtmlCanvasElement,
    context: CanvasRenderingContext2d,
    /// There is a picture not yet taken.
    fresh: Rc<Cell<bool>>,
    /// Tells of new pictures, in browsers that do.
    on_frame: Rc<RefCell<Option<Callback>>>,
    /// When the last picture taken shows, in seconds.
    last: Cell<f64>,
}

/// Asks the browser to call `then` once with the next picture. Says whether
/// it can (`HTMLVideoElement.requestVideoFrameCallback`).
fn on_next_frame(video: &HtmlVideoElement, then: &Callback) -> bool {
    js_sys::Reflect::get(video, &"requestVideoFrameCallback".into())
        .ok()
        .and_then(|f| f.dyn_into::<js_sys::Function>().ok())
        .is_some_and(|f| f.call1(video, then.as_ref()).is_ok())
}

impl Player {
    fn new(track: &MediaStreamTrack) -> Result<Self, JsValue> {
        let document = web_sys::window()
            .and_then(|w| w.document())
            .ok_or("no document")?;
        let video: HtmlVideoElement = document.create_element("video")?.dyn_into()?;
        // Phones otherwise play it over the page.
        video.set_attribute("playsinline", "")?;
        // Browsers let these play without being asked to.
        video.set_muted(true);
        video.set_autoplay(true);
        let canvas: HtmlCanvasElement = document.create_element("canvas")?.dyn_into()?;
        let options = js_sys::Object::new();
        js_sys::Reflect::set(&options, &"alpha".into(), &false.into())?;
        js_sys::Reflect::set(&options, &"willReadFrequently".into(), &true.into())?;
        let context: CanvasRenderingContext2d = canvas
            .get_context_with_context_options("2d", &options)?
            .ok_or("no canvas")?
            .dyn_into()?;

        let fresh = Rc::new(Cell::new(false));
        let on_frame = Rc::new(RefCell::new(None));
        let again = Callback::new({
            let (fresh, video) = (fresh.clone(), video.clone());
            let on_frame = Rc::downgrade(&on_frame);
            move || {
                fresh.set(true);
                if let Some(on_frame) = on_frame.upgrade()
                    && let Some(again) = &*on_frame.borrow()
                {
                    on_next_frame(&video, again);
                }
            }
        });
        if on_next_frame(&video, &again) {
            on_frame.replace(Some(again));
        }
        let stream = MediaStream::new()?;
        stream.add_track(track);
        video.set_src_object(Some(&stream));
        let ended = video.clone();
        media::play(&video, move |e| {
            // It was over before it began.
            if ended.src_object().is_some() {
                log::warn!("call: pictures: {e}");
            }
        });
        Ok(Self {
            video,
            canvas,
            context,
            fresh,
            on_frame,
            last: Cell::new(f64::NEG_INFINITY),
        })
    }

    fn take(&self) -> Option<Picture> {
        if self.video.ready_state() < HAVE_CURRENT_DATA || self.video.video_width() == 0 {
            return None;
        }
        let now = self.video.current_time();
        let new = match &*self.on_frame.borrow() {
            Some(_) => self.fresh.replace(false),
            None => (now - self.last.get()).abs() >= 1. / RATE,
        };
        if !new {
            return None;
        }
        self.last.set(now);
        self.read()
            .inspect_err(|e| log::warn!("call: pictures: {}", describe(e)))
            .ok()
    }

    fn read(&self) -> Result<Picture, JsValue> {
        let (w, h) = (
            f64::from(self.video.video_width()),
            f64::from(self.video.video_height()),
        );
        let by = (w.max(h) / LARGEST).max(1.);
        let (w, h) = ((w / by).round().max(1.), (h / by).round().max(1.));
        let (width, height) = (w as u32, h as u32);
        if (self.canvas.width(), self.canvas.height()) != (width, height) {
            self.canvas.set_width(width);
            self.canvas.set_height(height);
        }
        self.context
            .draw_image_with_html_video_element_and_dw_and_dh(&self.video, 0., 0., w, h)?;
        let mut bgra = self.context.get_image_data(0., 0., w, h)?.data().0;
        for pixel in bgra.as_chunks_mut::<4>().0 {
            pixel.swap(0, 2);
        }
        Ok(Picture {
            width,
            height,
            bgra,
        })
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.on_frame.replace(None);
        let _ = self.video.pause();
        self.video.set_src_object(None);
    }
}
