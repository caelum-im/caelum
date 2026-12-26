// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Looking at a picture or video of the open conversation on its own, over
//! the whole window: the whole file rather than the timeline's thumbnail,
//! zoomed with the wheel, a pinch or a double tap, moved by dragging, and
//! stepped through the conversation's other pictures and videos with the
//! arrow keys, the buttons at its sides or a swipe. Pulling it down or up
//! closes it. "Picture" means a video too here; `video.rs` plays them.
//!
//! A picture is decoded once, with copies of half the size and less (see
//! [`caelum_image::decode_levels`]), and drawn from the copy nearest in size
//! to how large it shows. Of one larger than Caelum decodes whole pictures
//! to, zoomed in, tiles in all its detail go over that.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use caelum_core::{Arriving, AttachmentKind, Message, MessageKind, MessageState};
use gpui::{
    AnyElement, AnyWindowHandle, App, ClickEvent, Context, CursorStyle, FocusHandle, FontWeight,
    HitboxBehavior, ImageSource, InteractiveElement as _, IntoElement, KeyBinding, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement as _, PinchEvent, Pixels, Point,
    RenderImage, ScrollDelta, ScrollEvent, ScrollSource, Size, Styled as _, Task, TouchDragEvent,
    TouchPhase, Window, div, point, prelude::FluentBuilder as _, relative, size,
};
use web_time::Instant;

use super::CaelumApp;
use super::media::MediaKey;
use super::video::{self, Film};
use crate::icons::{Icon, icon};
use crate::layout::{icon_inset, target_size};
use crate::motion::HoverFade;
use crate::state::Preview;
use crate::theme::space;
use crate::theme::{Palette, Type as _};
use crate::widgets::{avatar_or_image, icon_button_in};
use crate::zoom::{self, px};

gpui::actions!(
    viewer,
    [
        /// Show the conversation's picture before this one.
        ShowPrevious,
        /// Show the conversation's picture after this one.
        ShowNext,
        /// Make the picture larger.
        ZoomIn,
        /// Make the picture smaller.
        ZoomOut,
        /// Show the whole picture again.
        ZoomToFit,
        /// Play or pause the video.
        TogglePlay,
        /// Turn the video's sound off or on.
        ToggleMute,
    ]
);

/// The keys of the picture viewer.
pub(super) fn bind_keys(cx: &mut App) {
    let context = Some("MediaViewer");
    cx.bind_keys([
        KeyBinding::new("left", ShowPrevious, context),
        KeyBinding::new("right", ShowNext, context),
        KeyBinding::new("=", ZoomIn, context),
        KeyBinding::new("+", ZoomIn, context),
        KeyBinding::new("-", ZoomOut, context),
        KeyBinding::new("0", ZoomToFit, context),
        KeyBinding::new("space", TogglePlay, context),
        KeyBinding::new("k", TogglePlay, context),
        KeyBinding::new("m", ToggleMute, context),
    ]);
}

/// The longest side a whole picture is decoded to; larger ones shrink,
/// until they are zoomed in to where that shows.
/// The browser decodes on the page's only thread.
const LARGEST: u32 = if cfg!(target_family = "wasm") {
    2048
} else {
    4096
};
/// How much of a picture each tile of its [`Detail`] shows, either way.
const TILE: u32 = 1024;
/// The detail loads once the picture shows this much larger than the copy
/// there is.
const BLURRED: f32 = 1.1;
/// Zoomed in all the way, one pixel of the picture covers this many of
/// the screen's either way.
const MOST_MAGNIFIED: f32 = 4.;
/// A double tap or click zooms in at least this far from fitted.
const DOUBLE_TAP_ZOOM: f32 = 2.;
/// A notch of a mouse wheel zooms by this factor.
const WHEEL_STEP: f32 = 1.25;
/// The zoom keys and buttons zoom by this factor.
const KEY_STEP: f32 = 1.5;
/// Below this, the picture counts as fitted rather than zoomed in.
const ZOOMED: f32 = 1.01;
/// The bar over the picture, in UI pixels.
const BAR_HEIGHT: f32 = 56.;
/// Side of the buttons in it.
const BAR_BUTTON: f32 = 40.;
/// A finger moving this far is a drag rather than a tap.
const SLOP: f32 = 8.;
/// A mouse moving this far while pressed drags rather than clicks.
const MOUSE_SLOP: f32 = 4.;
/// Two taps this close in time and place are a double tap.
const DOUBLE_TAP_TIME: Duration = Duration::from_millis(350);
const DOUBLE_TAP_SLOP: f32 = 32.;
/// A swipe across this share of the stage goes to the next picture.
const SWIPE_SHARE: f32 = 0.2;
/// The gap between two pictures while swiping from one to the other.
const SWIPE_GAP: f32 = 24.;
/// Pulled up or down further than this, the picture closes.
const PULL_TO_CLOSE: f32 = 100.;

/// A picture shown over the window.
pub(super) struct Viewer {
    pub(super) key: MediaKey,
    message: Message,
    whole: Whole,
    /// How much larger than fitted the picture shows: 1 when it fits.
    zoom: f32,
    /// Where the picture's middle is from the stage's, in window pixels.
    offset: Point<f32>,
    /// A finger on the picture.
    touch: Option<Touch>,
    /// The mouse's left button, held on the picture.
    mouse: Option<MouseDrag>,
    /// The last tap, which a second one close to it makes a double tap.
    tap: Option<(Instant, Point<f32>)>,
    /// Where a pinch's fingers last were, from the stage's middle.
    pinch: Option<Point<f32>>,
    /// How far a finger has moved the picture sideways, swiping to the
    /// next, or up or down, pulling it to close.
    swipe: Point<f32>,
    focus: FocusHandle,
    /// What had focus before, to give it back on wide windows.
    restore: Option<FocusHandle>,
    closing: bool,
    decoding: Option<Task<()>>,
    window: AnyWindowHandle,
}

impl Viewer {
    pub(super) fn is_video(&self) -> bool {
        is_video(&self.message)
    }

    /// Whether the viewer shows `key`'s picture and is not on its way out.
    pub(super) fn shows(&self, key: &MediaKey) -> bool {
        &self.key == key && !self.closing
    }

    fn zoomed(&self) -> bool {
        self.zoom > ZOOMED
    }
}

/// The whole picture, as against the timeline's thumbnail, which shows
/// until it is ready.
enum Whole {
    Loading,
    Ready {
        /// Its own width and height in pixels.
        pixels: (u32, u32),
        /// The picture, no larger than [`LARGEST`], then copies each half
        /// the size of the one before.
        levels: Vec<Arc<RenderImage>>,
        /// Its file, for the detail.
        source: Source,
        detail: Detail,
    },
    /// A video, in the platform's player.
    Film(Box<Film>),
    /// Only the thumbnail shows, with why, if worth saying.
    Failed(Option<String>),
}

/// What a picture larger than [`LARGEST`] has beyond that.
enum Detail {
    /// Not needed so far, or no longer.
    None,
    Loading(#[expect(dead_code, reason = "held to go on")] Task<()>),
    Ready(Vec<Tile>),
    /// It cannot be had.
    Failed,
}

/// Part of a picture, by its left upper corner and size in it.
struct Tile {
    origin: Point<f32>,
    size: Size<f32>,
    image: Arc<RenderImage>,
}

/// Where the whole picture's file comes from.
#[derive(Clone)]
enum Source {
    Bytes(Arc<Vec<u8>>),
    File(PathBuf),
}

#[derive(Clone, Copy)]
struct Touch {
    /// Where the finger came down, which tells its events from others'.
    start: Point<Pixels>,
    last: Point<f32>,
    way: Way,
}

/// What a finger moving on the picture does.
#[derive(Clone, Copy, PartialEq)]
enum Way {
    /// Not yet past the slop: it may still be a tap.
    Undecided,
    /// Moves the zoomed picture.
    Pan,
    /// Swipes to the picture before or after.
    Swipe,
    /// Pulls the picture up or down to close it.
    Pull,
}

#[derive(Clone, Copy)]
struct MouseDrag {
    start: Point<f32>,
    last: Point<f32>,
    moved: bool,
}

/// Where the picture shows, in window pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Stage {
    origin: Point<f32>,
    size: Size<f32>,
}

impl Stage {
    /// `position` in the window, from the stage's middle.
    fn offset_of(&self, position: Point<Pixels>) -> Point<f32> {
        point(f32::from(position.x), f32::from(position.y))
            - self.origin
            - point(self.size.width / 2., self.size.height / 2.)
    }
}

/// The picture's measures, in window pixels.
#[derive(Clone, Copy, Debug)]
struct Layout {
    stage: Stage,
    /// The picture's own size, in its pixels.
    pixels: Size<f32>,
    /// The screen's pixels to a window pixel.
    scale: f32,
    /// At zoom 1.
    fitted: Size<f32>,
    /// The furthest it zooms in.
    most: f32,
}

impl Layout {
    fn shown(&self, zoom: f32) -> Size<f32> {
        size(self.fitted.width * zoom, self.fitted.height * zoom)
    }
}

/// The picture's size at zoom 1: as large as fits the stage, keeping its
/// shape, and, unless `enlarge`, no larger than its `natural` size, a
/// window pixel to each of its pixels, as browsers show pictures.
fn fitted(natural: Size<f32>, stage: Size<f32>, enlarge: bool) -> Size<f32> {
    if natural.width <= 0. || natural.height <= 0. {
        return size(1., 1.);
    }
    let scale = (stage.width / natural.width).min(stage.height / natural.height);
    let scale = if enlarge { scale } else { scale.min(1.) };
    size(
        (natural.width * scale).max(1.),
        (natural.height * scale).max(1.),
    )
}

/// The zoom at which each pixel of a picture of `pixels`, fitted at
/// `fitted`, covers `screen_pixels` of a screen with `scale` of them to a
/// window pixel.
fn zoom_for(screen_pixels: f32, pixels: Size<f32>, fitted: Size<f32>, scale: f32) -> f32 {
    screen_pixels * pixels.width / (fitted.width * scale)
}

/// The furthest a picture zooms in.
fn most_zoom(pixels: Size<f32>, fitted: Size<f32>, scale: f32) -> f32 {
    zoom_for(MOST_MAGNIFIED, pixels, fitted, scale).max(DOUBLE_TAP_ZOOM)
}

/// `offset` kept so that a picture shown at `shown` leaves no more of the
/// `stage` empty than it must: smaller than the stage either way, it stays
/// in the middle that way.
fn bounded(offset: Point<f32>, shown: Size<f32>, stage: Size<f32>) -> Point<f32> {
    let limit = |shown: f32, stage: f32| ((shown - stage) / 2.).max(0.);
    let (x, y) = (
        limit(shown.width, stage.width),
        limit(shown.height, stage.height),
    );
    point(offset.x.clamp(-x, x), offset.y.clamp(-y, y))
}

/// The offset that keeps the spot of the picture `at` (from the stage's
/// middle) under it as the zoom goes from `from` to `to`.
fn zoomed_about(offset: Point<f32>, from: f32, to: f32, at: Point<f32>) -> Point<f32> {
    at - (at - offset) * (to / from)
}

fn length(v: Point<f32>) -> f32 {
    v.x.hypot(v.y)
}

fn real(value: f32) -> Pixels {
    gpui::px(value)
}

/// A button of the bar over the picture, light on its dark backdrop.
pub(super) fn bar_button(
    id: &'static str,
    icon: Icon,
    label: &'static str,
    palette: &Palette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> HoverFade<gpui_base::Button> {
    let white = gpui::white();
    icon_button_in(id, icon, 20., white, label, palette, on_click)
        .size(target_size(BAR_BUTTON))
        .rounded_full()
        .colors(gpui::transparent_black(), white.opacity(0.14))
        .press(white.opacity(0.22))
}

/// Dims a disabled bar button, as `gpui_base` leaves it looking the same.
fn dim(button: gpui_base::Button, disabled: bool) -> gpui_base::Button {
    button.when(disabled, |b| b.opacity(0.4))
}

fn is_video(message: &Message) -> bool {
    message
        .attachment
        .as_ref()
        .is_some_and(|a| a.kind == AttachmentKind::Video)
}

/// Whether the viewer steps to `message`: to the pictures the timeline
/// shows, and to all videos if Caelum `plays` them.
fn viewable(message: &Message, preview: Option<&Preview>, plays: bool) -> bool {
    if message.kind == MessageKind::Redacted {
        return false;
    }
    match &message.attachment {
        Some(a) if a.kind == AttachmentKind::Video => {
            plays && message.state != MessageState::Sending
        }
        Some(a) => {
            a.kind == AttachmentKind::Image
                && !a.sticker
                && matches!(preview, Some(Preview::Ready { .. }))
        }
        None => false,
    }
}

impl CaelumApp {
    /// Whether a picture shows over the window.
    pub(super) fn viewing(&self) -> bool {
        self.viewer.as_ref().is_some_and(|v| !v.closing)
    }

    /// The video in the viewer, once it is there.
    pub(super) fn film(&mut self) -> Option<&mut Film> {
        match &mut self.viewer.as_mut()?.whole {
            Whole::Film(film) => Some(film),
            _ => None,
        }
    }

    /// Shows the picture or plays the video of `message`, in the open
    /// conversation, over the window.
    pub(super) fn view_media(
        &mut self,
        message: &Message,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = self.media_key(message, cx) else {
            return;
        };
        let narrow = zoom::viewport_width(window) < super::WIDE_LAYOUT;
        let restore = if let Some(old) = self.viewer.take() {
            release(old.whole, cx);
            old.restore
        } else {
            (!narrow).then(|| window.focused(cx)).flatten()
        };
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        self.open.menu = None;
        self.viewer = Some(Viewer {
            key,
            message: message.clone(),
            whole: Whole::Loading,
            zoom: 1.,
            offset: Point::default(),
            touch: None,
            mouse: None,
            tap: None,
            pinch: None,
            swipe: Point::default(),
            focus,
            restore,
            closing: false,
            decoding: None,
            window: window.window_handle(),
        });
        self.load_viewed(cx);
        cx.notify();
    }

    /// Lets the picture go, fading away.
    pub(super) fn close_viewer(&mut self, cx: &mut Context<Self>) {
        if let Some(viewer) = &mut self.viewer {
            viewer.closing = true;
            viewer.touch = None;
            viewer.mouse = None;
            viewer.decoding = None;
            self.pause_film(cx);
            cx.notify();
        }
    }

    /// The pictures before and after the one showing, as the timeline
    /// lists them.
    fn neighbors(&self, cx: &App) -> (Option<Message>, Option<Message>) {
        let Some(viewer) = &self.viewer else {
            return (None, None);
        };
        let (message, file) = caelum_core::file_of(&viewer.key.message_id);
        let Some(ix) = self.messages.shown.iter().position(|m| m.id == message) else {
            return (None, None);
        };
        let chat = self.chat.read(cx);
        let plays = self.hooks.video.is_some();
        let viewable = |m: &Message| viewable(m, chat.preview(&m.id), plays);
        // The files of one message come one after the other.
        let files = |m: &Message| -> Vec<Message> {
            std::iter::once(m.clone())
                .chain(m.further_files())
                .collect()
        };
        let here = files(&self.messages.shown[ix]);
        let mut earlier = here.iter().take(file).rev();
        let mut later = here.iter().skip(file + 1);
        (
            earlier.find(|m| viewable(m)).cloned().or_else(|| {
                let mut before = self.messages.shown[..ix].iter().rev();
                before.find_map(|m| files(m).into_iter().rev().find(viewable))
            }),
            later.find(|m| viewable(m)).cloned().or_else(|| {
                let mut after = self.messages.shown[ix + 1..].iter();
                after.find_map(|m| files(m).into_iter().find(viewable))
            }),
        )
    }

    /// Goes to the picture `step` (-1 or 1) from the one showing.
    pub(super) fn show_neighbor(
        &mut self,
        step: isize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.viewing() {
            return;
        }
        let (before, after) = self.neighbors(cx);
        let next = if step < 0 { before } else { after };
        if let Some(next) = next {
            self.view_media(&next, window, cx);
        }
    }

    /// Starts loading the whole picture: from the media cache where it was
    /// downloaded before, from the timeline where that has the whole file,
    /// and otherwise from the server, into the cache.
    fn load_viewed(&mut self, cx: &mut Context<Self>) {
        let Some(viewer) = &mut self.viewer else {
            return;
        };
        let video = viewer.is_video();
        if viewer.message.state == MessageState::Sending {
            // Not on the server yet; the timeline has what there is.
            viewer.whole = Whole::Failed(None);
            return;
        }
        let key = viewer.key.clone();
        let Some(attachment) = &viewer.message.attachment else {
            return;
        };
        let mime = super::media::openable_mime(attachment)
            .unwrap_or_else(|| if video { "video/mp4" } else { "image/*" }.into());
        let path = self.media_path(&key, &mime, cx);
        if caelum_core::fs::is_file(&path) {
            self.viewed_saved(&key, &path, cx);
            return;
        }
        if video {
            // The timeline has no more than a picture of it.
            self.fetch(&key, path, super::media::Then::View(key.clone()), cx);
            return;
        }
        let whole = match self.chat.read(cx).preview(&key.message_id) {
            Some(Preview::Ready {
                image, whole: true, ..
            }) => Some(image.data().1),
            _ => None,
        };
        match whole {
            Some(bytes) => self.decode_viewed(&key, Source::Bytes(bytes), cx),
            None => self.fetch(&key, path, super::media::Then::View(key.clone()), cx),
        }
    }

    /// The file of `key`'s picture is in the media cache at `path`.
    pub(super) fn viewed_saved(&mut self, key: &MediaKey, path: &Path, cx: &mut Context<Self>) {
        let Some(viewer) = self.viewer.as_ref().filter(|v| v.shows(key)) else {
            return;
        };
        if !viewer.is_video() {
            self.decode_viewed(key, Source::File(path.to_owned()), cx);
            return;
        }
        if let Whole::Film(film) = &viewer.whole
            && film.arrived(path)
        {
            cx.notify();
            return;
        }
        self.show_film(video::Reel::File(path.to_owned()), cx);
    }

    /// The start of `key`'s video is here, and the rest on its way.
    pub(super) fn viewed_arriving(
        &mut self,
        key: &MediaKey,
        file: Arc<Arriving>,
        cx: &mut Context<Self>,
    ) {
        let waits = self
            .viewer
            .as_ref()
            .is_some_and(|v| v.shows(key) && v.is_video() && matches!(v.whole, Whole::Loading));
        if waits {
            self.show_film(video::Reel::Arriving(file), cx);
        }
    }

    /// Plays the viewer's video from `reel`.
    fn show_film(&mut self, reel: video::Reel, cx: &mut Context<Self>) {
        let Some(viewer) = &self.viewer else {
            return;
        };
        let mime = viewer
            .message
            .attachment
            .as_ref()
            .and_then(super::media::openable_mime)
            .unwrap_or_default();
        let film = self.play_film(reel, &mime, viewer.window, cx);
        if let Some(viewer) = &mut self.viewer {
            let film = match film {
                Ok(film) => Whole::Film(Box::new(film)),
                Err(reason) => Whole::Failed(Some(reason)),
            };
            release(std::mem::replace(&mut viewer.whole, film), cx);
        }
        self.keep_rolling(cx);
        cx.notify();
    }

    /// The file of `key`'s picture could not be downloaded.
    pub(super) fn viewed_failed(&mut self, key: &MediaKey, cx: &mut Context<Self>) {
        if let Some(viewer) = self.viewer.as_mut().filter(|v| v.shows(key)) {
            let what = if viewer.is_video() {
                "Could not download the video"
            } else {
                "Could not download the whole picture"
            };
            let failed = Whole::Failed(Some(what.into()));
            release(std::mem::replace(&mut viewer.whole, failed), cx);
            cx.notify();
        }
    }

    fn decode_viewed(&mut self, key: &MediaKey, source: Source, cx: &mut Context<Self>) {
        let Some(viewer) = self.viewer.as_mut().filter(|v| v.shows(key)) else {
            return;
        };
        let key = key.clone();
        let file = source.clone();
        let work = async move {
            let bytes = file.read()?;
            let unreadable = || format!("{} cannot show this picture whole", crate::app_name());
            let kind = imagesize::image_type(&bytes).map_err(|_| unreadable())?;
            #[cfg(not(target_family = "wasm"))]
            let levels = caelum_image::decode_levels_now(kind, &bytes, LARGEST);
            #[cfg(target_family = "wasm")]
            let levels = caelum_image::decode_levels(kind, &bytes, LARGEST).await;
            levels.map_err(|e| {
                log::debug!("viewer: {e:#}");
                unreadable()
            })
        };
        // The browser build's only thread decodes, in slices.
        #[cfg(not(target_family = "wasm"))]
        let work = cx.background_executor().spawn(work);
        viewer.decoding = Some(cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |this, cx| {
                let Some(viewer) = this.viewer.as_mut().filter(|v| v.shows(&key)) else {
                    return;
                };
                viewer.decoding = None;
                viewer.whole = match result {
                    Ok(whole) => Whole::Ready {
                        pixels: whole.size,
                        levels: whole
                            .levels
                            .into_iter()
                            .map(|frames| Arc::new(RenderImage::new(frames)))
                            .collect(),
                        source,
                        detail: Detail::None,
                    },
                    Err(reason) => Whole::Failed(Some(reason)),
                };
                cx.notify();
            });
        }));
    }

    /// Loads the picture's detail once it shows larger than the copy there
    /// is, and lets go of it once the whole picture shows again.
    fn follow_detail(&mut self, layout: Layout, cx: &mut Context<Self>) {
        let Some(viewer) = &mut self.viewer else {
            return;
        };
        let (key, zoomed) = (viewer.key.clone(), viewer.zoomed());
        let shown = layout.shown(viewer.zoom).width * layout.scale;
        let Whole::Ready {
            pixels,
            levels,
            source,
            detail,
        } = &mut viewer.whole
        else {
            return;
        };
        if !zoomed {
            std::mem::replace(detail, Detail::None).release(cx);
            return;
        }
        let has = levels[0].size(0).width.0 as u32;
        if !matches!(detail, Detail::None) || pixels.0 <= has || shown < has as f32 * BLURRED {
            return;
        }
        let source = source.clone();
        let work = async move {
            let bytes = source.read()?;
            let kind = imagesize::image_type(&bytes).map_err(|e| e.to_string())?;
            #[cfg(not(target_family = "wasm"))]
            let tiles = caelum_image::decode_tiles_now(kind, &bytes, TILE);
            #[cfg(target_family = "wasm")]
            let tiles = caelum_image::decode_tiles(kind, &bytes, TILE).await;
            tiles.map_err(|e| format!("{e:#}"))
        };
        #[cfg(not(target_family = "wasm"))]
        let work = cx.background_executor().spawn(work);
        *detail = Detail::Loading(cx.spawn(async move |this, cx| {
            let tiles: Result<_, String> = work.await;
            let _ = this.update(cx, |this, cx| {
                let Some(viewer) = this.viewer.as_mut().filter(|v| v.shows(&key)) else {
                    return;
                };
                let Whole::Ready { detail, .. } = &mut viewer.whole else {
                    return;
                };
                *detail = match tiles {
                    Ok(tiles) => Detail::Ready(tiles.into_iter().map(Tile::from).collect()),
                    Err(e) => {
                        log::debug!("viewer: no detail: {e}");
                        Detail::Failed
                    }
                };
                cx.notify();
            });
        }));
    }

    /// The measures of the picture showing in a window of `window`'s size.
    fn viewer_layout(&self, window: &Window, cx: &App) -> Option<Layout> {
        let viewer = self.viewer.as_ref()?;
        let factor = zoom::factor();
        let insets = self.hooks.safe_area();
        let viewport = window.viewport_size();
        let bar = BAR_HEIGHT * factor;
        let controls = if viewer.is_video() {
            video::CONTROLS_HEIGHT * factor
        } else {
            0.
        };
        let stage = Stage {
            origin: point(insets.left * factor, insets.top * factor + bar),
            size: size(
                (f32::from(viewport.width) - (insets.left + insets.right) * factor).max(1.),
                (f32::from(viewport.height)
                    - (insets.top + insets.bottom) * factor
                    - bar
                    - controls)
                    .max(1.),
            ),
        };
        let known = match &viewer.whole {
            Whole::Ready { pixels, .. } => Some(*pixels),
            Whole::Film(film) => film.size(),
            _ => None,
        };
        let pixels = match known {
            Some(pixels) => Some(pixels),
            None => match self.chat.read(cx).preview(&viewer.key.message_id) {
                Some(Preview::Ready { size, whole, .. }) => {
                    let known = viewer.message.attachment.as_ref();
                    let dimensions = known.and_then(|a| a.dimensions);
                    Some(super::message::full_size(*size, *whole, dimensions))
                }
                _ => None,
            }
            .or(viewer
                .message
                .attachment
                .as_ref()
                .and_then(|a| a.dimensions)),
        }
        .unwrap_or((1024, 768));
        let scale = window.scale_factor().max(0.1);
        let pixels = size(pixels.0 as f32, pixels.1 as f32);
        // Phones fill the screen with small pictures too.
        let enlarge = zoom::viewport_width(window) < super::WIDE_LAYOUT;
        let fitted = fitted(pixels, stage.size, enlarge);
        Some(Layout {
            stage,
            pixels,
            scale,
            fitted,
            most: most_zoom(pixels, fitted, scale),
        })
    }

    /// Zooms to `to`, keeping the spot `at` (from the stage's middle) of
    /// the picture in place.
    fn zoom_viewer(&mut self, to: f32, at: Point<f32>, layout: Layout, cx: &mut Context<Self>) {
        let Some(viewer) = &mut self.viewer else {
            return;
        };
        let to = to.clamp(1., layout.most);
        viewer.offset = bounded(
            zoomed_about(viewer.offset, viewer.zoom, to, at),
            layout.shown(to),
            layout.stage.size,
        );
        viewer.zoom = to;
        self.follow_detail(layout, cx);
        cx.notify();
    }

    /// A double tap or click: back to fitted, or in to where a pixel of
    /// the picture is one of the screen's, at least [`DOUBLE_TAP_ZOOM`].
    fn toggle_zoom(&mut self, at: Point<f32>, layout: Layout, cx: &mut Context<Self>) {
        let Some(viewer) = &self.viewer else {
            return;
        };
        let to = if viewer.zoomed() {
            1.
        } else {
            zoom_for(1., layout.pixels, layout.fitted, layout.scale).max(DOUBLE_TAP_ZOOM)
        };
        self.zoom_viewer(to, at, layout, cx);
    }

    fn pan_viewer(&mut self, by: Point<f32>, layout: Layout) {
        if let Some(viewer) = &mut self.viewer {
            viewer.offset = bounded(
                viewer.offset + by,
                layout.shown(viewer.zoom),
                layout.stage.size,
            );
        }
    }

    fn viewer_wheel(&mut self, event: &ScrollEvent, layout: Layout, cx: &mut Context<Self>) {
        let Some(viewer) = &self.viewer else {
            return;
        };
        if event.source == ScrollSource::Touch || viewer.closing {
            return;
        }
        let at = layout.stage.offset_of(event.position);
        let (zoom, zoomed) = (viewer.zoom, viewer.zoomed());
        match event.delta {
            ScrollDelta::Lines(lines) if lines.y != 0. => {
                self.zoom_viewer(zoom * WHEEL_STEP.powf(lines.y), at, layout, cx)
            }
            ScrollDelta::Lines(_) => {}
            // A touchpad: with Ctrl, as browsers send a pinch, it zooms;
            // otherwise it moves a zoomed picture.
            ScrollDelta::Pixels(delta) => {
                if event.modifiers.control || event.modifiers.platform {
                    let by = (f32::from(delta.y) / 200.).exp();
                    self.zoom_viewer(zoom * by, at, layout, cx);
                } else if zoomed {
                    self.pan_viewer(point(f32::from(delta.x), f32::from(delta.y)), layout);
                    cx.notify();
                }
            }
        }
        cx.stop_propagation();
    }

    fn viewer_pinch(&mut self, event: &PinchEvent, layout: Layout, cx: &mut Context<Self>) {
        let Some(viewer) = &mut self.viewer else {
            return;
        };
        if viewer.closing {
            return;
        }
        let at = layout.stage.offset_of(event.position);
        // The fingers moving together move the picture.
        let moved = viewer.pinch.map(|last| at - last);
        viewer.pinch = match event.phase {
            TouchPhase::Ended | TouchPhase::Cancelled => None,
            _ => Some(at),
        };
        let zoom = viewer.zoom * (1. + event.delta).max(0.1);
        if let Some(moved) = moved {
            self.pan_viewer(moved, layout);
        }
        self.zoom_viewer(zoom, at, layout, cx);
    }

    fn viewer_mouse_down(&mut self, event: &MouseDownEvent) {
        if let Some(viewer) = self.viewer.as_mut().filter(|v| !v.closing) {
            let at = point(f32::from(event.position.x), f32::from(event.position.y));
            viewer.mouse = Some(MouseDrag {
                start: at,
                last: at,
                moved: false,
            });
        }
    }

    fn viewer_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        layout: Layout,
        cx: &mut Context<Self>,
    ) {
        let Some(viewer) = &mut self.viewer else {
            return;
        };
        let Some(drag) = &mut viewer.mouse else {
            return;
        };
        if !event.dragging() {
            // Released somewhere else.
            viewer.mouse = None;
            return;
        }
        let at = point(f32::from(event.position.x), f32::from(event.position.y));
        let delta = at - drag.last;
        drag.last = at;
        drag.moved |= length(at - drag.start) > MOUSE_SLOP;
        if drag.moved && viewer.zoomed() {
            self.pan_viewer(delta, layout);
            cx.notify();
        }
    }

    /// A click: twice zooms; once beside the picture closes it, and on a
    /// video plays or pauses it.
    fn viewer_mouse_up(&mut self, event: &MouseUpEvent, layout: Layout, cx: &mut Context<Self>) {
        let Some(viewer) = &mut self.viewer else {
            return;
        };
        if viewer.mouse.take().is_none_or(|drag| drag.moved) || viewer.closing {
            return;
        }
        let at = layout.stage.offset_of(event.position);
        if event.click_count == 2 {
            // What the first click did to the video is undone.
            self.toggle_film(cx);
            self.toggle_zoom(at, layout, cx);
            return;
        }
        let shown = layout.shown(viewer.zoom);
        let on_picture = (at.x - viewer.offset.x).abs() <= shown.width / 2.
            && (at.y - viewer.offset.y).abs() <= shown.height / 2.;
        if event.click_count == 1 {
            if on_picture {
                self.toggle_film(cx);
            } else {
                self.close_viewer(cx);
            }
        }
    }

    /// A finger on the stage, which it claims from the timeline's
    /// gestures: GPUI's own pans keep to one axis, and a zoomed picture
    /// moves either way.
    fn viewer_touch(
        &mut self,
        event: &TouchDragEvent,
        layout: Layout,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        /// What the touch leads to, once the viewer is let go of.
        enum Then {
            Nothing,
            Tap,
            Pan(Point<f32>),
            ToggleZoom(Point<f32>),
            Step(isize),
            Close,
        }
        let Some(viewer) = self.viewer.as_mut().filter(|v| !v.closing) else {
            return;
        };
        let at = point(f32::from(event.position.x), f32::from(event.position.y));
        if event.phase == TouchPhase::Started {
            viewer.touch = Some(Touch {
                start: event.start_position,
                last: at,
                way: Way::Undecided,
            });
            return;
        }
        let Some(mut touch) = viewer
            .touch
            .take()
            .filter(|t| t.start == event.start_position)
        else {
            return;
        };
        let start = point(f32::from(touch.start.x), f32::from(touch.start.y));
        let then = match event.phase {
            TouchPhase::Started => Then::Nothing,
            TouchPhase::Moved => {
                let mut delta = at - touch.last;
                touch.last = at;
                if touch.way == Way::Undecided {
                    let moved = at - start;
                    if length(moved) > SLOP {
                        touch.way = if viewer.zoomed() {
                            Way::Pan
                        } else if moved.x.abs() > moved.y.abs() {
                            Way::Swipe
                        } else {
                            Way::Pull
                        };
                        // The picture catches up with the finger.
                        delta = moved;
                    }
                }
                viewer.touch = Some(touch);
                match touch.way {
                    Way::Pan => Then::Pan(delta),
                    Way::Swipe => {
                        viewer.swipe.x += delta.x;
                        Then::Nothing
                    }
                    Way::Pull => {
                        viewer.swipe.y += delta.y;
                        Then::Nothing
                    }
                    Way::Undecided => return,
                }
            }
            TouchPhase::Ended => match touch.way {
                Way::Undecided => {
                    let now = Instant::now();
                    let double = viewer.tap.take().is_some_and(|(when, place)| {
                        now.duration_since(when) <= DOUBLE_TAP_TIME
                            && length(at - place) <= DOUBLE_TAP_SLOP
                    });
                    if double {
                        Then::ToggleZoom(layout.stage.offset_of(event.position))
                    } else {
                        viewer.tap = Some((now, at));
                        Then::Tap
                    }
                }
                Way::Pan => Then::Nothing,
                Way::Swipe => {
                    let far = layout.stage.size.width * SWIPE_SHARE;
                    let swiped = std::mem::take(&mut viewer.swipe).x;
                    if swiped < -far {
                        Then::Step(1)
                    } else if swiped > far {
                        Then::Step(-1)
                    } else {
                        Then::Nothing
                    }
                }
                Way::Pull => {
                    if std::mem::take(&mut viewer.swipe).y.abs() > PULL_TO_CLOSE {
                        Then::Close
                    } else {
                        Then::Nothing
                    }
                }
            },
            TouchPhase::Cancelled => {
                viewer.swipe = Point::default();
                Then::Nothing
            }
        };
        match then {
            Then::Nothing => {}
            Then::Pan(by) => self.pan_viewer(by, layout),
            Then::Tap => self.toggle_film(cx),
            Then::ToggleZoom(at) => {
                // What the first tap did to the video is undone.
                self.toggle_film(cx);
                self.toggle_zoom(at, layout, cx);
            }
            Then::Step(step) => self.show_neighbor(step, window, cx),
            Then::Close => self.close_viewer(cx),
        }
        cx.notify();
    }

    /// The picture over the window, while it shows or fades away.
    pub(super) fn render_viewer(
        &mut self,
        palette: &Palette,
        narrow: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        // A picture of a conversation no longer open goes.
        let elsewhere = self.viewer.as_ref().is_some_and(|v| {
            self.shown_conversation(cx).as_ref()
                != Some(&(v.key.account.clone(), v.key.conversation.clone()))
        });
        if elsewhere {
            self.close_viewer(cx);
        }
        let shown = crate::motion::presence(
            "viewer",
            self.viewing(),
            Duration::from_millis(180),
            window,
            cx,
        );
        let Some(shown) = shown else {
            if let Some(old) = self.viewer.take() {
                release(old.whole, cx);
            }
            return None;
        };
        if let Some(viewer) = self.viewer.as_mut().filter(|v| v.closing)
            && let Some(focus) = viewer.restore.take()
        {
            window.focus(&focus, cx);
        }
        let layout = self.viewer_layout(window, cx)?;
        if let Some(zoom) = self.viewer.as_ref().map(|v| v.zoom)
            && let Some(film) = self.film()
        {
            let shown = layout.shown(zoom);
            let pixels = |side: f32| (side * layout.scale).ceil() as u32;
            if film.show_at((pixels(shown.width), pixels(shown.height))) {
                self.keep_rolling(cx);
            }
        }
        let (before, after) = self.neighbors(cx);
        let (has_before, has_after) = (before.is_some(), after.is_some());
        let viewer = self.viewer.as_ref()?;
        let film = match &viewer.whole {
            Whole::Film(film) => Some(film.as_ref()),
            _ => None,
        };
        let video = viewer.is_video();
        let closing = viewer.closing;
        let message = viewer.message.clone();
        let white = gpui::white();
        let scale = window.scale_factor();
        let factor = zoom::factor();

        // Past the first or last picture, a swipe meets resistance.
        let resisted = |swipe: f32| {
            if (swipe > 0. && !has_before) || (swipe < 0. && !has_after) {
                swipe / 3.
            } else {
                swipe
            }
        };
        let swipe = point(resisted(viewer.swipe.x), viewer.swipe.y);
        let stage = layout.stage.size;
        let shown_size = layout.shown(viewer.zoom);
        let middle = point(stage.width / 2., stage.height / 2.) + viewer.offset + swipe;
        let place = |element: gpui::Img, middle: Point<f32>, size: Size<f32>| {
            element
                .absolute()
                .left(real(middle.x - size.width / 2.))
                .top(real(middle.y - size.height / 2.))
                .w(real(size.width))
                .h(real(size.height))
        };
        let preview = |id: &str| match self.chat.read(cx).preview(id) {
            Some(Preview::Ready { image, size, .. }) => Some((image.clone(), *size)),
            _ => None,
        };
        let picture = match &viewer.whole {
            Whole::Ready { levels, .. } => {
                // The smallest copy at least about as large as it shows.
                let wanted = shown_size.width * scale * 0.9;
                let level = levels
                    .iter()
                    .rev()
                    .find(|level| level.size(0).width.0 as f32 >= wanted)
                    .unwrap_or(&levels[0]);
                Some(place(
                    gpui::img(ImageSource::Render(level.clone())),
                    middle,
                    shown_size,
                ))
            }
            Whole::Film(film) if film.picture().is_some() => film.picture().map(|p| {
                place(
                    gpui::img(ImageSource::Render(p.clone())),
                    middle,
                    shown_size,
                )
            }),
            _ => preview(&viewer.key.message_id).map(|(image, _)| {
                place(
                    image.contain(shown_size.width / factor, shown_size.height / factor),
                    middle,
                    shown_size,
                )
            }),
        };
        let tiles: Vec<_> = match &viewer.whole {
            Whole::Ready {
                pixels,
                detail: Detail::Ready(tiles),
                ..
            } => {
                let scale = shown_size.width / pixels.0 as f32;
                let corner = middle - point(shown_size.width / 2., shown_size.height / 2.);
                tiles
                    .iter()
                    .map(|tile| {
                        let size = size(tile.size.width * scale, tile.size.height * scale);
                        let middle =
                            corner + tile.origin * scale + point(size.width / 2., size.height / 2.);
                        (tile, middle, size)
                    })
                    // Only those in sight take the window's memory.
                    .filter(|(_, middle, size)| {
                        (middle.x - stage.width / 2.).abs() < (size.width + stage.width) / 2.
                            && (middle.y - stage.height / 2.).abs()
                                < (size.height + stage.height) / 2.
                    })
                    .map(|(tile, middle, size)| {
                        let image = gpui::img(ImageSource::Render(tile.image.clone()));
                        place(image, middle, size)
                    })
                    .collect()
            }
            _ => Vec::new(),
        };
        // The picture swiped in from the side.
        let coming = if swipe.x < 0. {
            after
        } else if swipe.x > 0. {
            before
        } else {
            None
        };
        let coming = coming.and_then(|m| preview(&m.id)).map(|(image, pixels)| {
            let size = fitted(size(pixels.0 as f32, pixels.1 as f32), stage, narrow);
            let side = if swipe.x < 0. { 1. } else { -1. };
            let middle = point(
                stage.width / 2. + swipe.x + side * (stage.width + SWIPE_GAP),
                stage.height / 2.,
            );
            place(
                image.contain(size.width / factor, size.height / factor),
                middle,
                size,
            )
        });
        let loading_what = if video {
            "Loading the video…"
        } else {
            "Loading the whole picture…"
        };
        let loading =
            matches!(viewer.whole, Whole::Loading) || film.is_some_and(|film| film.loading());
        let status = match &viewer.whole {
            _ if loading => Some(match self.chat.read(cx).download(&message.id) {
                Some((received, total)) => {
                    format!("{loading_what} {}", super::media::progress(received, total))
                }
                None => loading_what.to_owned(),
            }),
            Whole::Failed(reason) => reason.clone(),
            Whole::Film(film) if film.error().is_some() => {
                Some(format!("{} cannot play this video", crate::app_name()))
            }
            _ => None,
        };
        let unplayable = film.is_some_and(|film| film.error().is_some());
        let playing = film.is_some_and(|film| film.playing());
        // The text sent with the picture, unless it is just its name.
        let caption = message.attachment.as_ref().and_then(|a| {
            let body = message.open_text();
            let body = body.trim();
            (!body.is_empty() && a.name.trim() != body).then(|| body.to_owned())
        });
        let zoomed = viewer.zoomed();
        let dragging = viewer.mouse.is_some_and(|d| d.moved);
        // Pulled away, the backdrop thins to show it lets go.
        let pull = (viewer.swipe.y.abs() / 400.).min(0.6);
        let backdrop = gpui::black().opacity(shown * (1. - pull));

        let entity = cx.entity().downgrade();
        let touch_layer = (!closing).then(|| {
            gpui::canvas(
                |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
                move |_, hitbox, window, _| {
                    // The hitbox, not the bounds, so the buttons over the
                    // picture keep their taps. Not `is_hovered` (nor
                    // `on_pinch`), which is false after a key press until
                    // the pointer moves.
                    let (pinched, over) = (entity.clone(), hitbox.clone());
                    window.on_mouse_event(move |event: &PinchEvent, phase, window, cx| {
                        if phase.bubble() && over.should_handle_scroll(window) {
                            let _ =
                                pinched.update(cx, |this, cx| this.viewer_pinch(event, layout, cx));
                            cx.stop_propagation();
                        }
                    });
                    window.on_mouse_event(move |event: &TouchDragEvent, phase, window, cx| {
                        if !phase.bubble() {
                            return;
                        }
                        if event.phase == TouchPhase::Started {
                            if window.default_prevented() || !hitbox.should_handle_scroll(window) {
                                return;
                            }
                            window.prevent_default();
                        }
                        let _ = entity
                            .update(cx, |this, cx| this.viewer_touch(event, layout, window, cx));
                    });
                },
            )
            .absolute()
            .size_full()
        });
        let side_button = |id: &'static str, icon: Icon, label: &'static str, step: isize| {
            div()
                .absolute()
                .top(relative(0.5))
                .mt(px(-24.))
                .when(step < 0, |d| d.left(px(16.)))
                .when(step > 0, |d| d.right(px(16.)))
                .occlude()
                .child(
                    bar_button(
                        id,
                        icon,
                        label,
                        palette,
                        cx.listener(move |this, _, window, cx| {
                            this.show_neighbor(step, window, cx)
                        }),
                    )
                    .size(px(48.))
                    .colors(gpui::black().opacity(0.45), gpui::black().opacity(0.7)),
                )
        };
        let stage_element = div()
            .id("viewer-stage")
            .relative()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .when(!closing, |d| {
                d.on_scroll(cx.listener(move |this, event: &ScrollEvent, _, cx| {
                    this.viewer_wheel(event, layout, cx)
                }))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, event: &MouseDownEvent, _, _| this.viewer_mouse_down(event)),
                )
                .on_mouse_move(cx.listener(move |this, event: &MouseMoveEvent, _, cx| {
                    this.viewer_mouse_move(event, layout, cx)
                }))
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(move |this, event: &MouseUpEvent, _, cx| {
                        this.viewer_mouse_up(event, layout, cx)
                    }),
                )
            })
            .when(zoomed, |d| {
                d.cursor(if dragging {
                    CursorStyle::ClosedHand
                } else {
                    CursorStyle::OpenHand
                })
            })
            .children(touch_layer)
            .children(coming)
            .children(picture)
            .children(tiles)
            .when(loading && preview(&viewer.key.message_id).is_none(), |d| {
                d.child(
                    div()
                        .absolute()
                        .inset_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(icon(Icon::Loader, 28., white.opacity(0.7))),
                )
            })
            .when(!narrow && has_before, |d| {
                d.child(side_button(
                    "viewer-before",
                    Icon::ChevronLeft,
                    "Previous picture",
                    -1,
                ))
            })
            .when(!narrow && has_after, |d| {
                d.child(side_button(
                    "viewer-after",
                    Icon::ChevronRight,
                    "Next picture",
                    1,
                ))
            })
            .child(
                div()
                    .absolute()
                    .bottom(px(16.))
                    .left_0()
                    .right_0()
                    .px_4()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_2()
                    .when_some(caption.filter(|_| !zoomed && !playing), |d, caption| {
                        d.child(
                            div()
                                .max_w(px(640.))
                                .px_3()
                                .py_2()
                                .rounded(px(10.))
                                .bg(gpui::black().opacity(0.6))
                                .t_small()
                                .text_color(white)
                                .child(caption),
                        )
                    })
                    .when_some(status, |d, status| {
                        d.child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .px_3()
                                .h(px(32.))
                                .rounded_full()
                                .bg(gpui::black().opacity(0.6))
                                .t_meta()
                                .text_color(white.opacity(0.85))
                                .when(loading, |d| {
                                    d.child(icon(Icon::Loader, 14., white.opacity(0.85)))
                                })
                                .child(status),
                        )
                    })
                    .when(unplayable, |d| {
                        let message = message.clone();
                        d.child(
                            super::action_chip(
                                "viewer-open-instead".into(),
                                "Open in another app",
                                None,
                                palette,
                            )
                            .colors(white.opacity(0.14), white.opacity(0.22))
                            .text_color(white)
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.open_media(&message, cx)),
                            ),
                        )
                    }),
            );
        let controls = video.then(|| video::controls(film, palette, cx));

        let bar = self.render_viewer_bar(&message, narrow, zoomed, layout, palette, cx);
        let insets = self.hooks.safe_area();
        Some(
            div()
                .id("viewer")
                .absolute()
                .inset_0()
                .track_focus(&viewer.focus)
                .key_context("MediaViewer")
                // The arrow keys move the video's slider while it has focus.
                .on_action(cx.listener(|this, _: &ShowPrevious, window, cx| {
                    if this.film_slider_focused(window) {
                        cx.propagate();
                    } else {
                        this.show_neighbor(-1, window, cx)
                    }
                }))
                .on_action(cx.listener(|this, _: &ShowNext, window, cx| {
                    if this.film_slider_focused(window) {
                        cx.propagate();
                    } else {
                        this.show_neighbor(1, window, cx)
                    }
                }))
                // The space bar presses a button that has focus.
                .on_action(cx.listener(|this, _: &TogglePlay, window, cx| {
                    let on_stage = this
                        .viewer
                        .as_ref()
                        .is_some_and(|v| v.focus.is_focused(window));
                    if on_stage || this.film_slider_focused(window) {
                        this.toggle_film(cx);
                    } else {
                        cx.propagate();
                    }
                }))
                .on_action(cx.listener(|this, _: &ToggleMute, _, cx| this.toggle_film_sound(cx)))
                .on_action(cx.listener(move |this, _: &ZoomIn, _, cx| {
                    if let Some(zoom) = this.viewer.as_ref().map(|v| v.zoom) {
                        this.zoom_viewer(zoom * KEY_STEP, Point::default(), layout, cx);
                    }
                }))
                .on_action(cx.listener(move |this, _: &ZoomOut, _, cx| {
                    if let Some(zoom) = this.viewer.as_ref().map(|v| v.zoom) {
                        this.zoom_viewer(zoom / KEY_STEP, Point::default(), layout, cx);
                    }
                }))
                .on_action(cx.listener(move |this, _: &ZoomToFit, _, cx| {
                    this.zoom_viewer(1., Point::default(), layout, cx)
                }))
                .occlude()
                .flex()
                .flex_col()
                .pt(px(insets.top))
                .pb(px(insets.bottom))
                .pl(px(insets.left))
                .pr(px(insets.right))
                .bg(backdrop)
                .text_color(white)
                .child(bar.opacity(shown))
                .child(stage_element.opacity(shown))
                .children(controls.map(|controls| controls.opacity(shown)))
                .children(crate::motion::inert(closing))
                .into_any_element(),
        )
    }

    /// The bar over the picture: who sent it and when, and what to do
    /// with it.
    fn render_viewer_bar(
        &self,
        message: &Message,
        narrow: bool,
        zoomed: bool,
        layout: Layout,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let white = gpui::white();
        let chat = self.chat.read(cx);
        let image = chat
            .active()
            .and_then(|a| a.avatar_image(message.sender_avatar.as_deref()));
        let sending = message.state == MessageState::Sending;
        let forwardable = !sending && message.state != MessageState::Failed;
        // Android has no dialog to ask where; it saves to the downloads.
        let can_save =
            !sending && (self.hooks.save_download.is_some() || !cfg!(target_os = "android"));
        let when = format!(
            "{}, {}",
            super::format_day(message.timestamp_ms),
            super::format_time(message.timestamp_ms)
        );
        let most_magnified = self
            .viewer
            .as_ref()
            .is_some_and(|v| v.zoom >= layout.most / ZOOMED);
        let cx: &Context<Self> = cx;
        let close = cx.listener(|this, _, _, cx| this.close_viewer(cx));
        // Zooms by `by` about the middle, or with none back to fitted.
        let zoom_by = move |by: Option<f32>| {
            cx.listener(move |this: &mut Self, _: &ClickEvent, _, cx| {
                if let Some(zoom) = this.viewer.as_ref().map(|v| v.zoom) {
                    let to = by.map_or(1., |by| zoom * by);
                    this.zoom_viewer(to, Point::default(), layout, cx);
                }
            })
        };
        let forward = message.id.clone();
        let save = message.clone();
        let open = message.clone();
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_1()
            .h(px(BAR_HEIGHT))
            // The picture on the gutter, 4px of it its own, or the button
            // back in its column.
            .pl(match narrow {
                true => icon_inset(target_size(BAR_BUTTON)),
                false => px(space::GUTTER - 4.),
            })
            .pr(icon_inset(target_size(BAR_BUTTON)))
            .when(narrow, |d| {
                d.child(bar_button(
                    "viewer-back",
                    Icon::ArrowLeft,
                    "Back",
                    palette,
                    cx.listener(|this, _, _, cx| this.close_viewer(cx)),
                ))
            })
            .child(div().px_1().child(avatar_or_image(
                image,
                &message.sender_id,
                &message.sender_name,
                32.,
                palette,
            )))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .truncate()
                            .t_name()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(white)
                            .child(message.sender_name.clone()),
                    )
                    .child(
                        div()
                            .truncate()
                            .t_meta()
                            .text_color(white.opacity(0.7))
                            .child(when),
                    ),
            )
            .when(!narrow, |d| {
                // Before the others, which stay under the pointer as it
                // comes and goes.
                d.when(zoomed, |d| {
                    d.child(bar_button(
                        "viewer-fit",
                        Icon::Minimize2,
                        "Show the whole picture",
                        palette,
                        zoom_by(None),
                    ))
                })
                .child(
                    bar_button(
                        "viewer-zoom-out",
                        Icon::ZoomOut,
                        "Zoom out",
                        palette,
                        zoom_by(Some(1. / KEY_STEP)),
                    )
                    .disabled(!zoomed)
                    .map(|b| dim(b, !zoomed)),
                )
                .child(
                    bar_button(
                        "viewer-zoom-in",
                        Icon::ZoomIn,
                        "Zoom in",
                        palette,
                        zoom_by(Some(KEY_STEP)),
                    )
                    .disabled(most_magnified)
                    .map(|b| dim(b, most_magnified)),
                )
            })
            .when(forwardable, |d| {
                d.child(bar_button(
                    "viewer-forward",
                    Icon::Forward,
                    "Forward",
                    palette,
                    cx.listener(move |this, _, window, cx| {
                        this.start_forward(forward.clone(), window, cx)
                    }),
                ))
            })
            .when(can_save, |d| {
                d.child(bar_button(
                    "viewer-save",
                    Icon::Download,
                    "Save",
                    palette,
                    cx.listener(move |this, _, _, cx| this.save(&save, cx)),
                ))
            })
            .when(!sending, |d| {
                d.child(bar_button(
                    "viewer-open",
                    Icon::ExternalLink,
                    "Open in another app",
                    palette,
                    cx.listener(move |this, _, _, cx| this.open_media(&open, cx)),
                ))
            })
            .when(!narrow, |d| {
                d.child(bar_button("viewer-close", Icon::X, "Close", palette, close))
            })
    }
}

impl Detail {
    fn release(self, cx: &mut App) {
        if let Detail::Ready(tiles) = self {
            for tile in tiles {
                cx.drop_image(tile.image, None);
            }
        }
    }
}

impl From<caelum_image::Tile> for Tile {
    fn from(tile: caelum_image::Tile) -> Self {
        let (width, height) = tile.frame.buffer().dimensions();
        Self {
            origin: point(tile.x as f32, tile.y as f32),
            size: size(width as f32, height as f32),
            image: Arc::new(RenderImage::new(vec![tile.frame])),
        }
    }
}

impl Source {
    fn read(&self) -> Result<Arc<Vec<u8>>, String> {
        match self {
            Source::Bytes(bytes) => Ok(bytes.clone()),
            Source::File(path) => caelum_core::fs::read(path)
                .map(Arc::new)
                .map_err(|e| format!("Could not read the picture: {e}")),
        }
    }
}

/// Gives the window's atlas back the space of a picture no longer shown.
fn release(whole: Whole, cx: &mut App) {
    match whole {
        Whole::Ready { levels, detail, .. } => {
            for level in levels {
                cx.drop_image(level, None);
            }
            detail.release(cx);
        }
        Whole::Film(film) => film.release(cx),
        Whole::Loading | Whole::Failed(_) => {}
    }
}

#[cfg(test)]
impl CaelumApp {
    /// The size of the whole picture the viewer has, once decoded.
    pub(super) fn viewed_pixels(&self) -> Option<(u32, u32)> {
        match &self.viewer.as_ref()?.whole {
            Whole::Ready { pixels, .. } => Some(*pixels),
            _ => None,
        }
    }

    /// Zooms the picture in `by` this much at its middle.
    pub(super) fn zoom_viewed(&mut self, by: f32, window: &Window, cx: &mut Context<Self>) {
        let layout = self.viewer_layout(window, cx).expect("viewing");
        let zoom = self.viewer.as_ref().map_or(1., |v| v.zoom);
        self.zoom_viewer(zoom * by, Point::default(), layout, cx);
    }

    /// How many tiles of the picture's detail there are.
    pub(super) fn viewed_tiles(&self) -> usize {
        match &self.viewer.as_ref().map(|v| &v.whole) {
            Some(Whole::Ready {
                detail: Detail::Ready(tiles),
                ..
            }) => tiles.len(),
            _ => 0,
        }
    }

    /// Where the video in the viewer stands.
    pub(super) fn film_status(&self) -> Option<crate::VideoStatus> {
        match &self.viewer.as_ref()?.whole {
            Whole::Film(film) => Some(film.status().clone()),
            _ => None,
        }
    }

    /// The message whose picture shows, how far it is zoomed and how far
    /// it moved from the middle, while the viewer is open.
    pub(super) fn viewer_state(&self) -> Option<(String, f32, (f32, f32))> {
        let viewer = self.viewer.as_ref().filter(|v| !v.closing)?;
        Some((
            viewer.message.id.clone(),
            viewer.zoom,
            (viewer.offset.x, viewer.offset.y),
        ))
    }

    /// The middle of the stage, in the window.
    pub(super) fn viewer_middle(&self, window: &Window, cx: &App) -> Point<Pixels> {
        let stage = self.viewer_layout(window, cx).expect("viewing").stage;
        point(
            real(stage.origin.x + stage.size.width / 2.),
            real(stage.origin.y + stage.size.height / 2.),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_fit_the_stage_and_only_phones_enlarge_them() {
        let stage = size(800., 600.);
        // Large: down to the stage, keeping its shape.
        assert_eq!(fitted(size(4000., 1000.), stage, false), size(800., 200.));
        assert_eq!(fitted(size(1000., 3000.), stage, false), size(200., 600.));
        // Small: as it is, or up to fill the stage on a phone.
        assert_eq!(fitted(size(100., 50.), stage, false), size(100., 50.));
        assert_eq!(fitted(size(100., 50.), stage, true), size(800., 400.));
    }

    #[test]
    fn zooming_reaches_four_screen_pixels_to_a_picture_pixel() {
        assert_eq!(most_zoom(size(4000., 1000.), size(800., 200.), 1.), 20.);
        assert_eq!(most_zoom(size(4000., 1000.), size(800., 200.), 2.), 10.);
        // A small picture still zooms in some way.
        assert_eq!(most_zoom(size(100., 50.), size(800., 400.), 2.), 2.);
        // A double tap shows a picture pixel to a screen pixel.
        assert_eq!(zoom_for(1., size(4000., 1000.), size(800., 200.), 2.), 2.5);
    }

    #[test]
    fn a_picture_moves_only_as_far_as_it_covers_the_stage() {
        let stage = size(800., 600.);
        // Wider than the stage: 100 pixels each way sideways, none upward.
        assert_eq!(
            bounded(point(500., 50.), size(1000., 400.), stage),
            point(100., 0.)
        );
        assert_eq!(
            bounded(point(-30., -50.), size(1000., 400.), stage),
            point(-30., 0.)
        );
    }

    #[test]
    fn zooming_keeps_the_spot_under_the_pointer() {
        // The spot 100 pixels right of the middle stays there at twice the
        // size: the picture's middle moves 100 pixels left.
        assert_eq!(
            zoomed_about(point(0., 0.), 1., 2., point(100., 0.)),
            point(-100., 0.)
        );
        // And back.
        assert_eq!(
            zoomed_about(point(-100., 0.), 2., 1., point(100., 0.)),
            point(0., 0.)
        );
    }

    #[test]
    fn stage_positions_count_from_its_middle() {
        let stage = Stage {
            origin: point(0., 56.),
            size: size(400., 600.),
        };
        assert_eq!(
            stage.offset_of(point(gpui::px(200.), gpui::px(356.))),
            point(0., 0.)
        );
        assert_eq!(
            stage.offset_of(point(gpui::px(0.), gpui::px(56.))),
            point(-200., -300.)
        );
    }
}
