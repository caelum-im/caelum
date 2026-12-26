// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Videos through the browser's own player: a `<video>` element that is
//! never put into the page. GPUI draws the page, on one canvas, so the
//! pictures are drawn to a second one and read back.

use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;

use caelum_ui::{PlaybackStatus, VideoDevice, VideoFrame, VideoPlayer, VideoStatus};
use wasm_bindgen::JsCast as _;
use wasm_bindgen::prelude::*;
use web_sys::{CanvasRenderingContext2d, HtmlCanvasElement, HtmlVideoElement};

use crate::files::{blob_url, describe};

/// The longest side of a picture read back: the page's only thread does.
const LARGEST: u32 = 1280;
/// The most pictures a second where the browser does not say when there is
/// a new one.
const RATE: f64 = 30.;
/// `HTMLMediaElement.HAVE_METADATA`: the size and duration are known.
const HAVE_METADATA: u16 = 1;
/// `HTMLMediaElement.HAVE_CURRENT_DATA`: there is a picture to show.
const HAVE_CURRENT_DATA: u16 = 2;

pub struct WebVideo;

impl VideoDevice for WebVideo {
    fn open(&self, path: &Path, _mime: &str) -> Result<Rc<dyn VideoPlayer>, String> {
        // Without its type, which the sender chose: browsers look at the
        // file, and refuse some types they could play.
        let url = blob_url(path, None)?;
        let player = Player::new(url).map_err(describe)?;
        player.play();
        Ok(Rc::new(player))
    }
}

type Callback = Closure<dyn FnMut()>;

struct Player {
    video: HtmlVideoElement,
    canvas: HtmlCanvasElement,
    context: CanvasRenderingContext2d,
    url: String,
    /// There is a picture not yet given.
    fresh: Rc<Cell<bool>>,
    /// Tells of new pictures, in browsers that do.
    on_frame: Rc<RefCell<Option<Callback>>>,
    /// When the last picture given shows, in seconds.
    last: Cell<f64>,
    fit: Cell<(u32, u32)>,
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
    fn new(url: String) -> Result<Self, JsValue> {
        let document = web_sys::window()
            .and_then(|w| w.document())
            .ok_or("no document")?;
        let video: HtmlVideoElement = document.create_element("video")?.dyn_into()?;
        // Phones otherwise play it over the page.
        video.set_attribute("playsinline", "")?;
        video.set_preload("auto");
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
        video.set_src(&url);
        Ok(Self {
            video,
            canvas,
            context,
            url,
            fresh,
            on_frame,
            last: Cell::new(f64::NEG_INFINITY),
            fit: Cell::new((0, 0)),
        })
    }

    /// Whether there is a picture to give.
    fn due(&self, fit: (u32, u32)) -> bool {
        // Zoomed in while paused, it is drawn again, sharper.
        let larger = fit.0 > self.fit.get().0;
        if larger || !self.video.paused() {
            self.fit.set(fit);
        }
        if self.on_frame.borrow().is_some() {
            return self.fresh.replace(false) || larger;
        }
        (self.video.current_time() - self.last.get()).abs() >= 1. / RATE || larger
    }

    fn draw(&self, fit: (u32, u32)) -> Result<VideoFrame, JsValue> {
        let (w, h) = (self.video.video_width(), self.video.video_height());
        let by = (f64::from(w) / f64::from(fit.0.clamp(1, LARGEST)))
            .max(f64::from(h) / f64::from(fit.1.clamp(1, LARGEST)))
            .max(1.);
        let side = |side: u32| ((f64::from(side) / by).round() as u32).max(1);
        let (width, height) = (side(w), side(h));
        if (self.canvas.width(), self.canvas.height()) != (width, height) {
            self.canvas.set_width(width);
            self.canvas.set_height(height);
        }
        let (w, h) = (f64::from(width), f64::from(height));
        self.context
            .draw_image_with_html_video_element_and_dw_and_dh(&self.video, 0., 0., w, h)?;
        let mut bgra = self.context.get_image_data(0., 0., w, h)?.data().0;
        for pixel in bgra.as_chunks_mut::<4>().0 {
            pixel.swap(0, 2);
        }
        Ok(VideoFrame {
            width,
            height,
            bgra,
        })
    }

    fn error(&self) -> Option<String> {
        if let Some(error) = self.video.error() {
            log::info!("video: {} {}", error.code(), error.message());
            return Some("The browser cannot play this video".to_owned());
        }
        // The browser plays the sound of a video whose pictures it does not
        // know.
        (self.video.ready_state() >= HAVE_METADATA && self.video.video_width() == 0)
            .then(|| "The browser cannot show this video's pictures".to_owned())
    }
}

impl VideoPlayer for Player {
    fn play(&self) {
        match self.video.play() {
            // Browsers may want a tap on the play button first: then it
            // stays paused, which shows.
            Ok(playing) => wasm_bindgen_futures::spawn_local(async move {
                if let Err(e) = wasm_bindgen_futures::JsFuture::from(playing).await {
                    log::info!("video: {}", describe(e));
                }
            }),
            Err(e) => log::warn!("video: {}", describe(e)),
        }
    }

    fn pause(&self) {
        let _ = self.video.pause();
    }

    fn seek(&self, position_ms: u64) {
        self.video.set_current_time(position_ms as f64 / 1000.);
    }

    fn set_muted(&self, muted: bool) {
        self.video.set_muted(muted);
    }

    fn status(&self) -> VideoStatus {
        let ms = |seconds: f64| (seconds.max(0.) * 1000.) as u64;
        let error = self.error();
        let known = self.video.ready_state() >= HAVE_METADATA;
        let ended = self.video.ended();
        VideoStatus {
            playback: PlaybackStatus {
                position_ms: ms(self.video.current_time()),
                duration_ms: Some(self.video.duration())
                    .filter(|d| d.is_finite())
                    .map(ms),
                playing: !self.video.paused() && !ended && error.is_none(),
                finished: ended,
            },
            loading: error.is_none()
                && (self.video.ready_state() < HAVE_CURRENT_DATA || self.video.seeking()),
            muted: self.video.muted(),
            size: known
                .then(|| (self.video.video_width(), self.video.video_height()))
                .filter(|&(w, h)| w > 0 && h > 0),
            error,
        }
    }

    fn frame(&self, fit: (u32, u32)) -> Option<VideoFrame> {
        if self.video.ready_state() < HAVE_CURRENT_DATA
            || self.video.video_width() == 0
            || !self.due(fit)
        {
            return None;
        }
        self.last.set(self.video.current_time());
        self.draw(fit)
            .inspect_err(|e| log::warn!("video: {}", describe(e.clone())))
            .ok()
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        let _ = self.video.pause();
        // Without a file, the element lets go of the decoder.
        let _ = self.video.remove_attribute("src");
        self.video.load();
        let _ = web_sys::Url::revoke_object_url(&self.url);
    }
}
