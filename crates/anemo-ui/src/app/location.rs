//! Places: sharing one, in place of the composer, and the ones messages
//! share.

use anemo_core::{Location, Message};
use gpui::{
    AnyElement, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    Styled as _, Subscription, Task, Window, div, prelude::FluentBuilder as _,
};
use gpui_base::input::{InputEvent, InputState};

use super::setup::{new_field, on_enter};
use super::{AnemoApp, format_time};
use crate::icons::{Icon, icon};
use crate::ime::Field;
use crate::motion::HoverFadeExt as _;
use crate::theme::{Palette, Type as _};
use crate::widgets::{Button, ButtonKind, button, target_size, text_field};
use crate::zoom::px;

/// A place being picked to share.
pub(super) struct LocationDraft {
    /// Coordinates, or a link to a map.
    pub place: Entity<InputState>,
    pub description: Entity<InputState>,
    /// Where the device is, once it said so, as `place` then has it.
    here: Option<Location>,
    /// The device is finding out where it is.
    locating: Option<Task<()>>,
    /// Why it could not.
    problem: Option<String>,
    _subscriptions: [Subscription; 3],
}

impl LocationDraft {
    /// The place picked, and whether it is where the user is.
    fn finished(&self, cx: &gpui::App) -> Option<(Location, bool)> {
        let written = self.place.read(cx).value().to_string();
        let here = self
            .here
            .clone()
            .filter(|here| here.coordinates() == written);
        let own = here.is_some();
        let mut location = here.or_else(|| Location::from_input(&written))?;
        let description = self.description.read(cx).value().trim().to_owned();
        location.description = (!description.is_empty()).then_some(description);
        Some((location, own))
    }
}

impl AnemoApp {
    /// Opens the editor to share a place.
    pub(super) fn start_location(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.open.editing.is_some() {
            self.cancel_editing(window, cx);
        }
        let place = new_field("52.5163, 13.3777", Field::Address, &self.hooks, window, cx);
        let description = new_field("", Field::Prose, &self.hooks, window, cx);
        let submit = |field: &Entity<InputState>, window: &mut Window, cx: &mut Context<Self>| {
            on_enter(field, |this, _, cx| this.submit_location(cx), window, cx)
        };
        self.open.location = Some(LocationDraft {
            _subscriptions: [
                submit(&place, window, cx),
                submit(&description, window, cx),
                // What was wrong may no longer be.
                cx.subscribe(&place, |this, _, event: &InputEvent, cx| {
                    if let (InputEvent::Change, Some(draft)) = (event, &mut this.open.location) {
                        draft.problem = None;
                        cx.notify();
                    }
                }),
            ],
            here: None,
            locating: None,
            problem: None,
            description,
            place: place.clone(),
        });
        // On a phone, the device is the likelier way to say where.
        if self.hooks.locate.is_none() || cfg!(not(target_os = "android")) {
            place.update(cx, |s, cx| s.focus(window, cx));
        }
        cx.notify();
    }

    pub(super) fn submit_location(&mut self, cx: &mut Context<Self>) {
        let Some(draft) = &mut self.open.location else {
            return;
        };
        let Some((location, own)) = draft.finished(cx) else {
            draft.problem = Some(
                "Write a latitude and a longitude, or paste a link to a place on a map.".into(),
            );
            return cx.notify();
        };
        self.open.location = None;
        self.chat
            .update(cx, |chat, _| chat.send_location(location, own));
        self.messages.jump_to_end();
        cx.notify();
    }

    /// Asks the device where it is, and writes that in the editor.
    pub(super) fn locate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(locate), Some(draft)) = (&self.hooks.locate, &mut self.open.location) else {
            return;
        };
        let found = locate();
        draft.problem = None;
        draft.locating = Some(cx.spawn_in(window, async move |this, cx| {
            let found = found.recv().await;
            let _ = this.update_in(cx, |this, window, cx| {
                let Some(draft) = &mut this.open.location else {
                    return;
                };
                draft.locating = None;
                match found {
                    Ok(Ok(here)) => {
                        let text = here.coordinates();
                        draft.here = Some(here);
                        let place = draft.place.clone();
                        place.update(cx, |field, cx| field.set_value(text, window, cx));
                    }
                    Ok(Err(problem)) => draft.problem = Some(problem),
                    // The user did not let it.
                    Err(_) => {}
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// The editor to share a place.
    pub(super) fn render_location_editor(
        &self,
        draft: &LocationDraft,
        palette: &Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let named = self.chat.read(cx).capabilities().named_places;
        let ready = draft.finished(cx).is_some();
        let locating = draft.locating.is_some();
        div()
            .id("location")
            .flex()
            .flex_col()
            .gap_3()
            .p_3()
            .rounded(px(10.))
            .border_1()
            .border_color(palette.border)
            .bg(palette.elevated)
            .child(
                div()
                    .t_name()
                    .text_color(palette.foreground)
                    .child("Share a location"),
            )
            .when(self.hooks.locate.is_some(), |d| {
                d.child(
                    div().flex().child(
                        button(
                            "location-here",
                            if locating {
                                "Finding out where you are…"
                            } else {
                                "Use where I am"
                            },
                            ButtonKind::Outline,
                            palette,
                            cx.listener(|this, _, window, cx| this.locate(window, cx)),
                        )
                        .disabled(locating)
                        .flex_none(),
                    ),
                )
            })
            .child(text_field(
                "location-place",
                "Coordinates or a link to a map",
                &draft.place,
                palette,
                window,
                cx,
            ))
            .when(named, |d| {
                d.child(text_field(
                    "location-description",
                    "What is there (optional)",
                    &draft.description,
                    palette,
                    window,
                    cx,
                ))
            })
            .children(draft.problem.clone().map(|problem| {
                div()
                    .t_small()
                    .text_color(palette.destructive)
                    .child(problem)
            }))
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(button(
                        "location-cancel",
                        "Cancel",
                        ButtonKind::Secondary,
                        palette,
                        cx.listener(|this, _, _, cx| {
                            this.open.location = None;
                            cx.notify();
                        }),
                    ))
                    .child(
                        button(
                            "location-send",
                            "Share",
                            ButtonKind::Primary,
                            palette,
                            cx.listener(|this, _, _, cx| this.submit_location(cx)),
                        )
                        .disabled(!ready),
                    ),
            )
    }

    /// The place a message shares. A map would tell whoever makes it who
    /// looks at what, so it opens in the browser, when asked to.
    pub(super) fn render_place(
        &self,
        message: &Message,
        place: &Location,
        palette: &Palette,
        cx: &Context<Self>,
    ) -> AnyElement {
        let live = place
            .live_until
            .map(|until| (until > now_ms(), format_time(until)));
        let title = match (&place.description, live.is_some()) {
            (Some(description), _) => description.clone(),
            (None, true) => "Live location".to_owned(),
            (None, false) => "Location".to_owned(),
        };
        let mut details = vec![place.coordinates()];
        if let Some(accuracy) = place.accuracy.filter(|u| *u >= 1.) {
            details.push(match accuracy {
                far if far >= 1000. => format!("within {:.0} km", far / 1000.),
                near => format!("within {near:.0} m"),
            });
        }
        let state = live.as_ref().map(|(on, until)| match on {
            true => format!("Shared until {until}"),
            false => "No longer shared; this is where it was last".to_owned(),
        });
        let color = match live.is_some_and(|(on, _)| on) {
            true => palette.primary,
            false => palette.muted_foreground,
        };
        let link = place.map_link();
        Button::new(gpui::ElementId::Name(
            format!("place-{}", message.id).into(),
        ))
        .accessibility_label(format!("{title}: open the map"))
        .flex()
        .items_center()
        .gap_3()
        .max_w(px(360.))
        .p_3()
        .rounded(px(10.))
        .border_1()
        .border_color(palette.border)
        .cursor_pointer()
        .hover_fade(palette.elevated, palette.accent)
        .on_click(cx.listener(move |this, _, _, cx| {
            this.hooks.open_url(&link, cx);
            cx.stop_propagation();
        }))
        .child(
            div()
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .size(target_size(36.))
                .rounded(px(18.))
                .bg(palette.muted)
                .child(icon(Icon::MapPin, 18., color)),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .gap(px(2.))
                .child(
                    div()
                        .t_body()
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .line_clamp(2)
                        .child(title),
                )
                .children(
                    details
                        .into_iter()
                        .chain(state)
                        .map(|line| div().t_meta().opacity(0.75).child(line)),
                )
                .child(div().t_small().text_color(palette.brand).child("Open map")),
        )
        .into_any_element()
    }
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}
