// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Playing a video of the open conversation in the viewer, through the
//! platform's player: its pictures as they come due, and under them the
//! button to pause, the slider to seek with, the time and the sound.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use caelum_core::{Arriving, format_duration};
use gpui::{
    AnyWindowHandle, App, AppContext as _, Context, Entity, FocusHandle, IntoElement,
    ParentElement as _, RenderImage, Styled as _, Subscription, Task, Window, div,
    prelude::FluentBuilder as _, relative,
};
use web_time::Instant;

use gpui_base::slider::{
    Slider, SliderEvent, SliderIndicator, SliderState, SliderThumb, SliderTrack,
};

use super::CaelumApp;
use super::viewer::bar_button;
use crate::icons::Icon;
use crate::theme::{Palette, Type as _};
use crate::zoom::px;
use crate::{VideoFrame, VideoPlayer, VideoStatus};

/// How often a playing video is asked for its next picture.
const TICK: Duration = Duration::from_millis(8);
/// How long a paused player has to come up with a larger picture.
const SHARPENING: Duration = Duration::from_millis(500);
/// The bar under the video, in UI pixels.
pub(super) const CONTROLS_HEIGHT: f32 = 56.;

/// Where a video plays from.
pub(super) enum Reel {
    File(PathBuf),
    /// As far as it is here.
    Arriving(Arc<Arriving>),
}

/// A video open in the viewer.
pub(super) struct Film {
    /// The file, if it was still downloading when it opened.
    arriving: Option<Arc<Arriving>>,
    player: Rc<dyn VideoPlayer>,
    status: VideoStatus,
    /// The picture showing.
    picture: Option<Arc<RenderImage>>,
    /// The one before, which the window may still draw.
    last: Option<Arc<RenderImage>>,
    /// How large it shows, in the screen's pixels.
    fit: (u32, u32),
    /// Until when to ask a paused player for a larger picture.
    sharpening: Option<Instant>,
    /// The position, in seconds.
    slider: Entity<SliderState>,
    slider_focus: FocusHandle,
    /// While the slider is dragged: whether to play on after.
    dragged: Option<bool>,
    window: AnyWindowHandle,
    ticker: Option<Task<()>>,
    _sought: Subscription,
}

impl Film {
    pub(super) fn picture(&self) -> Option<&Arc<RenderImage>> {
        self.picture.as_ref()
    }

    /// Width and height in pixels, once known.
    pub(super) fn size(&self) -> Option<(u32, u32)> {
        self.status.size
    }

    pub(super) fn error(&self) -> Option<&str> {
        self.status.error.as_deref()
    }

    pub(super) fn playing(&self) -> bool {
        self.dragged.unwrap_or(self.status.playback.playing)
    }

    /// Nothing shows yet, and nothing went wrong.
    pub(super) fn loading(&self) -> bool {
        // Once all of it is here, only the first picture takes a moment
        // worth telling.
        let waits = self.arriving.as_ref().is_some_and(|file| {
            self.status.loading && file.part(u64::MAX) == caelum_core::Part::OnItsWay
        });
        (self.picture.is_none() || waits) && self.status.error.is_none()
    }

    /// All of the file is at `path` now. Says no if it has to be opened
    /// there.
    pub(super) fn arrived(&self, path: &Path) -> bool {
        match &self.arriving {
            Some(file) if self.status.error.is_none() => {
                file.kept(path);
                true
            }
            _ => false,
        }
    }

    /// It shows at `fit` from now on. Says whether the player should be
    /// asked for a larger picture for that.
    pub(super) fn show_at(&mut self, fit: (u32, u32)) -> bool {
        let before = std::mem::replace(&mut self.fit, fit);
        let larger = fit.0 > before.0 && self.picture.is_some();
        if larger {
            self.sharpening = Some(Instant::now() + SHARPENING);
        }
        larger
    }

    #[cfg(test)]
    pub(super) fn status(&self) -> &VideoStatus {
        &self.status
    }

    /// Stops it, and gives the window's atlas back its space.
    pub(super) fn release(self, cx: &mut App) {
        for picture in self.picture.into_iter().chain(self.last) {
            cx.drop_image(picture, None);
        }
    }

    /// Takes what is new from the player. Says whether anything shows
    /// differently.
    fn advance(&mut self, cx: &mut App) -> bool {
        let frame = self.player.frame(self.fit).and_then(render_image);
        let mut status = self.player.status();
        // The time shows in seconds, and the slider moves with pictures.
        let seconds = |status: &VideoStatus| status.playback.position_ms / 1000;
        let changed = frame.is_some()
            || seconds(&status) != seconds(&self.status)
            || status
                != VideoStatus {
                    playback: crate::PlaybackStatus {
                        position_ms: status.playback.position_ms,
                        ..self.status.playback
                    },
                    ..self.status.clone()
                };
        if status.error.is_some() && self.status.error.is_none() {
            // It may still play the sound.
            self.player.pause();
            status.playback.playing = false;
        }
        self.status = status;
        if let Some(frame) = frame {
            let before = self.picture.replace(frame);
            if let Some(unused) = std::mem::replace(&mut self.last, before) {
                cx.drop_image(unused, None);
            }
        }
        changed
    }
}

pub(super) fn render_image(frame: VideoFrame) -> Option<Arc<RenderImage>> {
    let buffer = image::RgbaImage::from_raw(frame.width, frame.height, frame.bgra)?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(buffer)])))
}

impl CaelumApp {
    /// Opens a video in the platform's player and plays it.
    pub(super) fn play_film(
        &mut self,
        reel: Reel,
        mime: &str,
        window: AnyWindowHandle,
        cx: &mut Context<Self>,
    ) -> Result<Film, String> {
        let device = self.hooks.video.clone().ok_or("There is no player")?;
        // One sound at a time.
        self.stop_audio(cx);
        let (player, arriving) = match reel {
            Reel::File(path) => (device.open(&path, mime)?, None),
            Reel::Arriving(file) => (device.open_arriving(file.clone(), mime)?, Some(file)),
        };
        let slider = cx.new(|_| SliderState::new().step(0.));
        let sought = cx.subscribe(&slider, |this, _, event: &SliderEvent, cx| match event {
            SliderEvent::Change(to) => this.drag_film(to.end(), cx),
            SliderEvent::Release(to) => this.drop_film(to.end(), cx),
        });
        Ok(Film {
            arriving,
            status: player.status(),
            player,
            picture: None,
            last: None,
            fit: (u32::MAX, u32::MAX),
            sharpening: None,
            slider,
            slider_focus: cx.focus_handle(),
            dragged: None,
            window,
            ticker: None,
            _sought: sought,
        })
    }

    /// Asks the player for pictures for as long as more come.
    pub(super) fn keep_rolling(&mut self, cx: &mut Context<Self>) {
        let Some(film) = self.film().filter(|f| f.ticker.is_none()) else {
            return;
        };
        let window = film.window;
        film.ticker = Some(cx.spawn(async move |this, cx| {
            loop {
                let going = cx
                    .update_window(window, |_, window, cx| {
                        this.update(cx, |this, cx| this.roll(window, cx))
                            .unwrap_or(false)
                    })
                    .unwrap_or(false);
                if !going {
                    break;
                }
                cx.background_executor().timer(TICK).await;
            }
        }));
    }

    /// Shows the video's next picture if it is time for it. Says whether
    /// more are to come.
    fn roll(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(film) = self.film() else {
            return false;
        };
        if film.advance(cx) {
            let playback = film.status.playback;
            if film.dragged.is_none()
                && let Some(duration) = playback.duration_ms
            {
                film.slider.update(cx, |slider, cx| {
                    let duration = duration as f32 / 1000.;
                    if slider.max_value() != duration {
                        slider.set_max(duration, window, cx);
                    }
                    slider.set_value(playback.position_ms as f32 / 1000., window, cx);
                });
            }
            cx.notify();
        }
        let Some(film) = self.film() else {
            return false;
        };
        let status = &film.status;
        let sharpening = film.sharpening.is_some_and(|until| Instant::now() < until);
        let going =
            status.error.is_none() && (status.playback.playing || status.loading || sharpening);
        if !going {
            film.ticker = None;
        }
        going
    }

    /// The slider is dragged to `seconds`: shows the picture there.
    pub(super) fn drag_film(&mut self, seconds: f32, cx: &mut Context<Self>) {
        if let Some(film) = self.film() {
            if film.dragged.is_none() {
                film.dragged = Some(film.status.playback.playing);
                film.player.pause();
            }
            film.player.seek((seconds.max(0.) * 1000.) as u64);
            self.keep_rolling(cx);
            cx.notify();
        }
    }

    /// The slider is let go of at `seconds`.
    pub(super) fn drop_film(&mut self, seconds: f32, cx: &mut Context<Self>) {
        self.drag_film(seconds, cx);
        if let Some(film) = self.film()
            && film.dragged.take() == Some(true)
        {
            film.player.play();
            film.status = film.player.status();
        }
    }

    /// Plays or pauses the video. One that cannot be shown does not play, as
    /// only its sound would.
    pub(super) fn toggle_film(&mut self, cx: &mut Context<Self>) {
        if let Some(film) = self.film() {
            if film.status.playback.playing {
                film.player.pause();
            } else if film.error().is_none() {
                film.player.play();
            }
            film.status = film.player.status();
            self.keep_rolling(cx);
            cx.notify();
        }
    }

    /// Pauses the video, if one plays.
    pub(super) fn pause_film(&mut self, cx: &mut Context<Self>) {
        if self.film().is_some_and(|f| f.status.playback.playing) {
            self.toggle_film(cx);
        }
    }

    pub(super) fn toggle_film_sound(&mut self, cx: &mut Context<Self>) {
        if let Some(film) = self.film() {
            film.player.set_muted(!film.status.muted);
            film.status = film.player.status();
            cx.notify();
        }
    }

    /// Whether the slider has the keyboard's focus.
    pub(super) fn film_slider_focused(&mut self, window: &Window) -> bool {
        self.film()
            .is_some_and(|f| f.slider_focus.is_focused(window))
    }
}

/// The bar under `film`, or the space for it until there is one.
pub(super) fn controls(
    film: Option<&Film>,
    palette: &Palette,
    cx: &Context<CaelumApp>,
) -> gpui::Div {
    let white = gpui::white();
    let bar = div()
        .flex()
        .flex_none()
        .items_center()
        .gap_2()
        .h(px(CONTROLS_HEIGHT))
        .w_full()
        .max_w(px(960.))
        .mx_auto()
        .px_2();
    let Some(film) = film.filter(|f| f.error().is_none()) else {
        return bar;
    };
    let playback = film.status.playback;
    let (play, play_label) = if film.playing() {
        (Icon::Pause, "Pause")
    } else {
        (Icon::Play, "Play")
    };
    let (sound, sound_label) = if film.status.muted {
        (Icon::VolumeX, "Unmute")
    } else {
        (Icon::Volume2, "Mute")
    };
    let time = |ms: u64| {
        div()
            .flex_none()
            .min_w(px(36.))
            .text_center()
            .t_meta()
            .text_color(white.opacity(0.85))
            .child(format_duration(ms))
    };
    let position = if film.dragged.is_some() {
        (film.slider.read(cx).value().end() * 1000.) as u64
    } else {
        playback.position_ms
    };
    bar.child(bar_button(
        "film-play",
        play,
        play_label,
        palette,
        cx.listener(|this, _, _, cx| this.toggle_film(cx)),
    ))
    .child(time(position))
    .child(seek_bar(film, playback.duration_ms.is_some(), cx))
    .when_some(playback.duration_ms, |d, duration| d.child(time(duration)))
    .child(bar_button(
        "film-sound",
        sound,
        sound_label,
        palette,
        cx.listener(|this, _, _, cx| this.toggle_film_sound(cx)),
    ))
}

fn seek_bar(film: &Film, seekable: bool, cx: &App) -> impl IntoElement {
    let white = gpui::white();
    let slider = &film.slider;
    let played = relative(slider.read(cx).percentage().end);
    Slider::new(slider)
        .horizontal()
        .disabled(!seekable)
        .accessibility_label("Position")
        .track_focus(&film.slider_focus)
        .flex_1()
        .min_w_0()
        .child(
            // Taller than the line it shows, to be easy to hit.
            SliderTrack::new(slider)
                .disabled(!seekable)
                .relative()
                .flex()
                .items_center()
                .h(px(40.))
                .mx_2()
                .when(seekable, |d| d.cursor_pointer())
                .child(
                    SliderIndicator::new(slider)
                        .relative()
                        .w_full()
                        .h(px(4.))
                        .rounded_full()
                        .bg(white.opacity(0.3))
                        .child(div().h_full().w(played).rounded_full().bg(white))
                        .when(seekable, |d| {
                            d.child(
                                SliderThumb::new(slider)
                                    .absolute()
                                    .left(played)
                                    .top(px(-5.))
                                    // layout: the middle of the thumb is where the video is
                                    .ml(px(-7.))
                                    .size(px(14.))
                                    .rounded_full()
                                    .bg(white),
                            )
                        }),
                ),
        )
}
