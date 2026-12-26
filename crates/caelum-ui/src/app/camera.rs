// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! The camera's picture while the user aims at a QR code, over everything
//! else in the window. Only where the platform does not show it itself.

use std::sync::Arc;

use gpui::{
    AnyElement, App, Context, FocusHandle, InteractiveElement as _, IntoElement, ObjectFit,
    ParentElement as _, RenderImage, SharedString, Styled as _, StyledImage as _, Task, Window,
    div, img, prelude::FluentBuilder as _,
};

use super::CaelumApp;
use super::video::render_image;
use crate::icons::{Icon, icon};
use crate::theme::{Palette, Type as _};
use crate::widgets::{ButtonKind, button};
use crate::zoom::px;
use crate::{CameraShows, PlatformHooks};

/// The picture's place, in UI pixels: as wide as most cameras see.
const PICTURE: (f32, f32) = (480., 270.);

/// How often to look for a camera while one would be of use.
const LOOK_AGAIN: std::time::Duration = std::time::Duration::from_secs(3);

pub(super) struct CameraLayer {
    text: SharedString,
    picture: Option<Arc<RenderImage>>,
    /// The one before, which the window may still draw.
    last: Option<Arc<RenderImage>>,
    focus: FocusHandle,
    /// What had focus before, to give it back.
    restore: Option<FocusHandle>,
}

impl CameraLayer {
    /// Gives the window's atlas back its space.
    fn release(&mut self, cx: &mut App) {
        for picture in self.picture.take().into_iter().chain(self.last.take()) {
            cx.drop_image(picture, None);
        }
    }
}

impl CaelumApp {
    pub(super) fn follow_camera(
        hooks: &PlatformHooks,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Task<()>> {
        let view = hooks.qr_scanner.as_ref()?.view.as_ref()?;
        let shows = view.shows.clone();
        Some(cx.spawn_in(window, async move |this, cx| {
            while let Ok(shows) = shows.recv().await {
                let alive =
                    this.update_in(cx, |this, window, cx| this.camera_shows(shows, window, cx));
                if alive.is_err() {
                    break;
                }
            }
        }))
    }

    /// Notices a camera plugged in while the window offers to scan a code.
    pub(super) fn look_for_cameras(
        hooks: &PlatformHooks,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Task<()>> {
        hooks.qr_scanner.as_ref()?.is_there.as_ref()?;
        Some(cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(LOOK_AGAIN).await;
                let alive = this.update_in(cx, |this, window, cx| {
                    let offers = this.adding_account
                        || this.security.read(cx).is_open()
                        || this.chat.read(cx).signed_in().next().is_none();
                    if offers && this.camera.is_none() && window.is_window_active() {
                        this.chat.update(cx, |chat, cx| chat.look_for_camera(cx));
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        }))
    }

    pub(super) fn camera_shows(
        &mut self,
        shows: CameraShows,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match shows {
            CameraShows::Starting => {
                let restore = match self.camera.take() {
                    Some(mut old) => {
                        old.release(cx);
                        old.restore
                    }
                    None => window.focused(cx),
                };
                let focus = cx.focus_handle();
                window.focus(&focus, cx);
                self.open.menu = None;
                self.camera = Some(CameraLayer {
                    text: "Starting the camera…".into(),
                    picture: None,
                    last: None,
                    focus,
                    restore,
                });
            }
            CameraShows::Picture(frame) => {
                let Some(layer) = &mut self.camera else {
                    return;
                };
                let Some(picture) = render_image(frame) else {
                    return;
                };
                layer.text = "Point the camera at the code on your other device.".into();
                let before = layer.picture.replace(picture);
                if let Some(unused) = std::mem::replace(&mut layer.last, before) {
                    cx.drop_image(unused, None);
                }
            }
            CameraShows::Problem(problem) => {
                let Some(layer) = &mut self.camera else {
                    return;
                };
                layer.text = problem.into();
                layer.release(cx);
            }
            CameraShows::Closed => {
                let Some(mut layer) = self.camera.take() else {
                    return;
                };
                layer.release(cx);
                if let Some(focus) = layer.restore {
                    window.focus(&focus, cx);
                }
            }
        }
        cx.notify();
    }

    /// Asks the platform to close the camera; the layer goes once it did.
    pub(super) fn close_camera(&self) {
        if let Some(view) = self.hooks.qr_scanner.as_ref().and_then(|s| s.view.as_ref()) {
            (view.close)();
        }
    }

    pub(super) fn render_camera(
        &self,
        palette: &Palette,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let layer = self.camera.as_ref()?;
        let overlay = div()
            .id("camera-overlay")
            .track_focus(&layer.focus)
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center();
        let picture = div()
            .flex()
            .items_center()
            .justify_center()
            .w_full()
            .h(px(PICTURE.1))
            .rounded(px(8.))
            .overflow_hidden()
            .bg(palette.muted)
            .map(|d| match &layer.picture {
                Some(picture) => d.child(
                    img(picture.clone())
                        .size_full()
                        .object_fit(ObjectFit::Contain),
                ),
                None => d.child(icon(Icon::QrCode, 48., palette.muted_foreground)),
            });
        Some(
            self.hooks
                .pad_dialog(overlay, 16.)
                .bg(gpui::black().opacity(0.5))
                .occlude()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_4()
                        .w_full()
                        .max_w(px(PICTURE.0 + 40.))
                        .p_5()
                        .rounded(px(12.))
                        .bg(palette.surface)
                        .border_1()
                        .border_color(palette.border)
                        .shadow_lg()
                        .child(
                            div()
                                .t_title()
                                .text_color(palette.foreground)
                                .child("Scan a QR code"),
                        )
                        .child(picture)
                        .child(
                            div()
                                .t_small()
                                .text_color(palette.muted_foreground)
                                .child(layer.text.clone()),
                        )
                        .child(div().flex().justify_end().child(button(
                            "camera-cancel",
                            "Cancel",
                            ButtonKind::Secondary,
                            palette,
                            cx.listener(|this, _, _, _| this.close_camera()),
                        ))),
                )
                .into_any_element(),
        )
    }
}
