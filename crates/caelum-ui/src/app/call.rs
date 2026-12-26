// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! The call the user is in, and those that ring. Where its conversation is
//! open on a wide window, a call has a place above the messages; it can fill
//! the window, as it does on phones, and is a bar at the top otherwise.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use caelum_call::View;
use caelum_core::{KeyTrust, Voucher, format_duration};
use gpui::{
    AnyElement, App, Context, Entity, Hsla, InteractiveElement as _, IntoElement, ObjectFit,
    ParentElement as _, Render, RenderImage, Styled as _, StyledImage as _, Subscription, Task,
    Window, div, img, prelude::FluentBuilder as _, relative,
};

use super::CaelumApp;
use super::video::render_image;
use crate::VideoFrame;
use crate::icons::{Icon, icon};
use crate::layout::slot_bar;
use crate::motion::HoverFade;
use crate::state::ChatState;
use crate::state::calls::{Current, Person, Phase, Ringing, Shows, warning};
use crate::theme::{Palette, Type as _};
use crate::widgets::{
    ButtonKind, Tone, avatar_or_image, button, icon_button_in, icon_label_button, notice,
};
use crate::zoom::px;

/// How often to look for a new picture, and how often for anything else.
const PICTURES: Duration = Duration::from_millis(16);
const SLOWER: Duration = Duration::from_millis(100);
/// Louder than this counts as speaking.
const SPEAKS: f32 = 0.05;
/// The height of the place above the messages without pictures.
const SMALL_STAGE: f32 = 220.;
/// How much another row of people adds to it.
const SMALL_ROW: f32 = 100.;
/// A picture in a corner: the user's own, or the camera beside a screen.
const SMALL: (f32, f32) = (168., 112.);

/// Where a call shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Place {
    /// In a bar at the top of the window.
    Bar,
    /// Above the messages of its conversation.
    Stage,
    /// Over the whole window.
    Full,
}

/// A picture that is showing.
#[derive(Default)]
struct Shown {
    picture: Option<Arc<RenderImage>>,
    /// The one before, which the window may still draw.
    last: Option<Arc<RenderImage>>,
}

impl Shown {
    fn show(&mut self, picture: Arc<RenderImage>, cx: &mut App) {
        let before = self.picture.replace(picture);
        if let Some(unused) = std::mem::replace(&mut self.last, before) {
            cx.drop_image(unused, None);
        }
    }

    fn release(&mut self, cx: &mut App) {
        for picture in self.picture.take().into_iter().chain(self.last.take()) {
            cx.drop_image(picture, None);
        }
    }
}

/// The view of the call the user is in. It redraws by itself as pictures
/// come.
pub(super) struct CallView {
    chat: Entity<ChatState>,
    pub(super) place: Place,
    /// Whether it fills the window, if the user chose.
    pub(super) full: Option<bool>,
    narrow: bool,
    insets: crate::Insets,
    /// What each of the others shows, and whether that is a screen beside
    /// their camera.
    theirs: HashMap<(String, bool), Shown>,
    own: Shown,
    /// Who speaks.
    speaking: Vec<String>,
    /// How long the call went on when this was last drawn, in seconds.
    seconds: u64,
    ticker: Option<Task<()>>,
    _follow: Subscription,
}

impl CallView {
    pub(super) fn new(chat: Entity<ChatState>, cx: &mut Context<Self>) -> Self {
        let follow = cx.observe(&chat, |this, _, cx| this.follow(cx));
        let mut this = Self {
            chat,
            place: Place::Bar,
            full: None,
            narrow: false,
            insets: Default::default(),
            theirs: HashMap::new(),
            own: Shown::default(),
            speaking: Vec::new(),
            seconds: 0,
            ticker: None,
            _follow: follow,
        };
        this.follow(cx);
        this
    }

    /// Goes on for as long as the call does.
    fn follow(&mut self, cx: &mut Context<Self>) {
        let goes_on = self.chat.read(cx).calls.current.is_some();
        if goes_on && self.ticker.is_none() {
            self.ticker = Some(cx.spawn(async move |this, cx| {
                loop {
                    let next = this.update(cx, |this, cx| this.tick(cx));
                    let Ok(wait) = next else { break };
                    cx.background_executor().timer(wait).await;
                }
            }));
        } else if !goes_on && self.ticker.is_some() {
            self.ticker = None;
            self.full = None;
            self.speaking.clear();
            self.own.release(cx);
            for shown in self.theirs.values_mut() {
                shown.release(cx);
            }
            self.theirs.clear();
        }
        cx.notify();
    }

    /// Takes what is new, and says when to look again.
    fn tick(&mut self, cx: &mut Context<Self>) -> Duration {
        let chat = self.chat.read(cx);
        let Some(call) = &chat.calls.current else {
            return SLOWER;
        };
        let people = chat.in_call();
        let own_view = call.own_view().cloned();
        let seconds = elapsed(call, cx).map_or(0, |t| t.as_secs());
        let mut changed = std::mem::replace(&mut self.seconds, seconds) != seconds;
        let speaking: Vec<String> = people
            .iter()
            .filter(|p| p.level > SPEAKS)
            .map(|p| p.id.clone())
            .collect();
        changed |= speaking != self.speaking;
        self.speaking = speaking;

        // In the bar none are drawn, so none are taken.
        let draws = self.place != Place::Bar;
        let mut pictures = own_view.is_some();
        match own_view {
            Some(view) if draws => {
                if let Some(picture) = view.take().and_then(image) {
                    self.own.show(picture, cx);
                    changed = true;
                }
            }
            Some(_) => {}
            None => self.own.release(cx),
        }
        let shown: HashMap<(String, bool), Option<Arc<View>>> = people
            .into_iter()
            .flat_map(|p| {
                let camera = p.pictures.then_some(((p.id.clone(), false), p.view));
                let screen = p.screen.map(|screen| ((p.id, true), Some(screen)));
                camera.into_iter().chain(screen)
            })
            .collect();
        let gone: Vec<(String, bool)> = self
            .theirs
            .keys()
            .filter(|id| !shown.contains_key(*id))
            .cloned()
            .collect();
        for id in gone {
            if let Some(mut shown) = self.theirs.remove(&id) {
                shown.release(cx);
                changed = true;
            }
        }
        for (id, view) in shown {
            pictures = true;
            let new = view.filter(|_| draws);
            if let Some(picture) = new.and_then(|view| view.take()).and_then(image) {
                self.theirs.entry(id).or_default().show(picture, cx);
                changed = true;
            }
        }
        if changed {
            cx.notify();
        }
        if pictures && draws { PICTURES } else { SLOWER }
    }

    /// Whether anyone's picture is to show, which takes room.
    fn has_pictures(&self, cx: &App) -> bool {
        let chat = self.chat.read(cx);
        let own = chat.calls.current.as_ref();
        own.is_some_and(|call| call.camera != Shows::Off || call.screen == Shows::On)
            || chat.in_call().iter().any(Person::shows)
    }
}

fn image(picture: caelum_call::Picture) -> Option<Arc<RenderImage>> {
    render_image(VideoFrame {
        width: picture.width,
        height: picture.height,
        bgra: picture.bgra,
    })
}

fn elapsed(call: &Current, cx: &App) -> Option<Duration> {
    let now = cx.background_executor().now();
    call.since.map(|since| now.saturating_duration_since(since))
}

/// How the call stands, in a word or as its length.
fn standing(call: &Current, cx: &App) -> String {
    match call.phase {
        Phase::Calling => "Calling…".into(),
        Phase::Ringing => "Ringing…".into(),
        Phase::Connecting => "Connecting…".into(),
        Phase::Interrupted => "Connection lost. Waiting for it to come back…".into(),
        Phase::On => format_duration(elapsed(call, cx).map_or(0, |t| t.as_millis() as u64)),
    }
}

/// What the user is told of who could listen in.
fn vouched(by: Voucher, palette: &Palette) -> (Icon, Hsla, &'static str) {
    if let Some(says) = warning(by) {
        return (Icon::ShieldAlert, palette.warning, says);
    }
    match by {
        Voucher::Key(KeyTrust::Verified) => {
            (Icon::ShieldCheck, palette.success, "Verified with OMEMO")
        }
        _ => (Icon::Lock, palette.muted_foreground, "Encrypted with OMEMO"),
    }
}

/// A round button to steer the call with.
fn control(
    id: &'static str,
    shows: Icon,
    label: &'static str,
    colors: (Hsla, Hsla, Hsla),
    size: f32,
    palette: &Palette,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> HoverFade<gpui_base::Button> {
    let (rest, hover, ink) = colors;
    icon_button_in(id, shows, size * 0.45, ink, label, palette, on_click)
        .size(px(size))
        .rounded_full()
        .colors(rest, hover)
}

impl CallView {
    fn controls(&self, size: f32, palette: &Palette, cx: &Context<Self>) -> Option<gpui::Div> {
        let call = self.chat.read(cx).calls.current.as_ref()?;
        let (muted, camera, made) = (call.muted, call.camera, call.is_made());
        let shares = call.screen != Shows::Off;
        let can_share = call.can_share;
        let quiet = (
            palette.fill_selected,
            palette.border_strong,
            palette.foreground,
        );
        let lit = (palette.foreground, palette.foreground, palette.background);
        let end = (
            palette.destructive,
            palette.destructive.opacity(0.85),
            palette.destructive_foreground,
        );
        let bar = self.place == Place::Bar;
        let films = camera != Shows::Off;
        let device = self.chat.read(cx).calls.device.as_ref().filter(|_| !bar);
        let ear = device.and_then(|device| device.loudspeaker());
        let turns = camera == Shows::On && device.is_some_and(|d| d.has_other_camera());
        Some(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(size * 0.25))
                .child(control(
                    "call-sound",
                    if muted { Icon::MicOff } else { Icon::Mic },
                    if muted {
                        "Turn the microphone on"
                    } else {
                        "Mute"
                    },
                    if muted { lit } else { quiet },
                    size,
                    palette,
                    cx.listener(move |this, _, _, cx| {
                        this.chat.update(cx, |chat, cx| chat.set_muted(!muted, cx));
                    }),
                ))
                .children(ear.map(|loud| {
                    control(
                        "call-loudspeaker",
                        Icon::Volume2,
                        if loud {
                            "Turn the loudspeaker off"
                        } else {
                            "Turn the loudspeaker on"
                        },
                        if loud { lit } else { quiet },
                        size,
                        palette,
                        cx.listener(move |this, _, _, cx| {
                            if let Some(device) = &this.chat.read(cx).calls.device {
                                device.set_loudspeaker(!loud);
                            }
                            cx.notify();
                        }),
                    )
                }))
                .when(!bar, |d| {
                    d.child(control(
                        "call-camera",
                        if films { Icon::Video } else { Icon::VideoOff },
                        if films {
                            "Turn the camera off"
                        } else {
                            "Turn the camera on"
                        },
                        if films { lit } else { quiet },
                        size,
                        palette,
                        cx.listener(move |this, _, _, cx| {
                            this.chat.update(cx, |chat, cx| chat.set_camera(!films, cx));
                        }),
                    ))
                })
                .when(turns, |d| {
                    d.child(control(
                        "call-switch-camera",
                        Icon::SwitchCamera,
                        "Use the other camera",
                        quiet,
                        size,
                        palette,
                        cx.listener(|this, _, _, cx| {
                            if let Some(device) = &this.chat.read(cx).calls.device {
                                device.switch_camera();
                            }
                        }),
                    ))
                })
                .when(can_share && !bar, |d| {
                    let (rest, hover, ink) = if shares { lit } else { quiet };
                    let ink = if made { ink } else { ink.opacity(0.4) };
                    let share = control(
                        "call-screen",
                        Icon::ScreenShare,
                        match (shares, call.screen_sounds) {
                            (true, true) => "Stop sharing your screen and its sound",
                            (true, false) => "Stop sharing your screen",
                            (false, _) => "Share your screen",
                        },
                        (rest, hover, ink),
                        size,
                        palette,
                        cx.listener(move |this, _, _, cx| {
                            this.chat
                                .update(cx, |chat, cx| chat.set_screen(!shares, cx));
                        }),
                    );
                    d.child(share.disabled(!made))
                })
                .child(control(
                    "call-end",
                    Icon::PhoneOff,
                    "Hang up",
                    end,
                    size,
                    palette,
                    cx.listener(|this, _, _, cx| {
                        this.chat.update(cx, |chat, cx| chat.hang_up(cx));
                    }),
                )),
        )
    }

    /// How many there are.
    fn count_controls(&self, cx: &App) -> usize {
        let calls = &self.chat.read(cx).calls;
        let device = calls.device.as_ref();
        let ear = device.is_some_and(|device| device.loudspeaker().is_some());
        let turns = device.is_some_and(|device| device.has_other_camera());
        let call = calls.current.as_ref();
        let turns = turns && call.is_some_and(|call| call.camera == Shows::On);
        let shares = call.is_some_and(|call| call.can_share);
        3 + [ear, turns, shares].iter().filter(|there| **there).count()
    }

    /// Fills the window with the call, or lets the rest show again.
    pub(super) fn set_full(&mut self, full: bool, cx: &mut Context<Self>) {
        self.full = Some(full);
        cx.notify();
        // The window lays itself out for it.
        self.chat.update(cx, |_, cx| cx.notify());
    }

    fn render_bar(&self, palette: &Palette, cx: &Context<Self>) -> Option<AnyElement> {
        let call = self.chat.read(cx).calls.current.as_ref()?;
        let ink = palette.foreground;
        // Only what is wrong: there is little room.
        let warns = call
            .vouched
            .map(|by| vouched(by, palette))
            .filter(|(shows, ..)| *shows == Icon::ShieldAlert);
        let label = match &warns {
            Some((.., says)) => format!("Show the call with {}. {says}", call.name),
            None => format!("Show the call with {}", call.name),
        };
        Some(
            slot_bar(palette)
                .bg(palette.accent_subtle)
                .child(
                    crate::widgets::Button::new("call-show")
                        .accessibility_label(label)
                        .flex()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .items_center()
                        .justify_start()
                        .gap_3()
                        .cursor_pointer()
                        .on_click(cx.listener(|this, _, _, cx| {
                            let narrow = this.narrow;
                            this.chat.update(cx, |chat, cx| chat.show_call(cx));
                            if narrow {
                                this.set_full(true, cx);
                            }
                        }))
                        .child(icon(Icon::Phone, 16., palette.success))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .t_name()
                                .text_color(ink)
                                .child(call.name.clone()),
                        )
                        .child(
                            div()
                                .flex_none()
                                .t_small()
                                .text_color(palette.muted_foreground)
                                .child(standing(call, cx)),
                        )
                        .children(warns.map(|(shows, ink, _)| icon(shows, 16., ink))),
                )
                .children(self.controls(32., palette, cx))
                .into_any_element(),
        )
    }

    /// Someone in the call: their picture, or who they are.
    fn render_person(
        &self,
        person: &Person,
        face: f32,
        under: Option<String>,
        palette: &Palette,
        cx: &Context<Self>,
    ) -> gpui::Div {
        let chat = self.chat.read(cx);
        let speaks = self.speaking.contains(&person.id);
        let shown = |screen: bool| {
            let shown = self.theirs.get(&(person.id.clone(), screen));
            shown.and_then(|shown| shown.picture.clone())
        };
        // The screen has more to see.
        let (picture, camera) = match shown(true) {
            Some(screen) => (Some(screen), shown(false)),
            None => (shown(false), None),
        };
        let name = |ink: Hsla| {
            div()
                .flex()
                .items_center()
                .gap_1()
                .min_w_0()
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .t_name()
                        .text_color(ink)
                        .child(person.name.clone()),
                )
                .when(person.muted, |d| d.child(icon(Icon::MicOff, 14., ink)))
        };
        let tile = div()
            .relative()
            .flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .rounded(px(8.))
            .overflow_hidden()
            .border_2()
            .border_color(if speaks {
                palette.success
            } else {
                gpui::transparent_black()
            });
        match picture {
            Some(picture) => tile
                .bg(gpui::black())
                .child(
                    img(picture)
                        .size_full()
                        .rounded(px(6.))
                        .object_fit(ObjectFit::Contain),
                )
                // In line with the user's own picture, which has no border
                // around, as the other one below is.
                .child(
                    div()
                        .absolute()
                        .left(px(6.))
                        .bottom(px(6.))
                        .max_w(relative(0.8))
                        .px_2()
                        .py_1()
                        .rounded(px(6.))
                        .bg(gpui::black().opacity(0.55))
                        .child(name(gpui::white())),
                )
                .children(camera.map(|picture| {
                    self.corner(picture, ObjectFit::Cover, palette)
                        .top(px(6.))
                        .right(px(6.))
                })),
            None => {
                let account = chat
                    .calls
                    .current
                    .as_ref()
                    .and_then(|c| chat.account(&c.account));
                tile.flex_col()
                    .items_center()
                    .justify_center()
                    .gap_3()
                    .p_2()
                    .child(avatar_or_image(
                        account.and_then(|a| a.avatar_image(person.avatar.as_deref())),
                        &person.address,
                        &person.name,
                        face,
                        palette,
                    ))
                    .child(name(palette.foreground))
                    .children(under.map(|under| {
                        div()
                            .t_small()
                            .text_color(palette.muted_foreground)
                            .child(under)
                    }))
            }
        }
    }

    /// A small picture at the right, over a larger one.
    fn corner(&self, picture: Arc<RenderImage>, fits: ObjectFit, palette: &Palette) -> gpui::Div {
        let (width, height) = if self.narrow { (96., 128.) } else { SMALL };
        div()
            .absolute()
            .right(px(8.))
            .w(px(width))
            .h(px(height))
            .rounded(px(8.))
            .overflow_hidden()
            .bg(gpui::black())
            .border_1()
            .border_color(palette.border)
            .child(img(picture).size_full().rounded(px(7.)).object_fit(fits))
    }

    fn render_stage(
        &self,
        palette: &Palette,
        window: &mut Window,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let chat = self.chat.read(cx);
        let call = chat.calls.current.as_ref()?;
        let people = chat.in_call();
        let full = self.place == Place::Full;
        let stands = standing(call, cx);
        let alone = people.len() == 1;
        // As square as it gets: phones are taller than wide.
        let size = window.viewport_size();
        let tall = full && size.height > size.width;
        let columns = match full || self.has_pictures(cx) {
            true => columns(people.len(), tall),
            false => flat_columns(people.len()),
        };
        let face = match (full, people.len() > columns) {
            (true, _) => 96.,
            (false, false) => 64.,
            (false, true) => 48.,
        };
        let shows = |id: &(String, bool)| alone && id.0 == people[0].id;
        let shows_theirs = self.theirs.keys().any(shows);
        // It stands under the name already otherwise.
        let told = (shows_theirs || !alone).then(|| stands.clone());
        let vouched = call.vouched.map(|by| vouched(by, palette));
        let tells = told.is_some() || vouched.is_some();
        let told = |centered: bool| {
            div()
                .flex()
                .items_center()
                .gap_2()
                .t_small()
                .text_color(palette.muted_foreground)
                .when(centered, |d| d.flex_none().justify_center())
                .children(told.clone().map(|told| div().flex_none().child(told)))
                .children(vouched.map(|(shows, ink, says)| {
                    div()
                        .flex()
                        .min_w_0()
                        .items_center()
                        .gap_1()
                        .child(icon(shows, 14., ink))
                        .child(div().min_w_0().truncate().child(says))
                }))
        };
        let rows = people.chunks(columns.max(1)).map(|row| {
            div()
                .flex()
                .flex_1()
                .min_h_0()
                .w_full()
                .gap_2()
                .children(row.iter().map(|person| {
                    let under = alone.then(|| stands.clone());
                    self.render_person(person, face, under, palette, cx)
                }))
        });
        // All of a screen is worth seeing.
        let fits = match call.screen {
            Shows::On => ObjectFit::Contain,
            _ => ObjectFit::Cover,
        };
        let own = self
            .own
            .picture
            .clone()
            .map(|picture| self.corner(picture, fits, palette).bottom(px(8.)));
        let resize = control(
            "call-full",
            if full {
                Icon::Minimize2
            } else {
                Icon::Maximize2
            },
            if full {
                "Make the call smaller"
            } else {
                "Fill the window with the call"
            },
            (
                gpui::transparent_black(),
                palette.fill_hover,
                palette.muted_foreground,
            ),
            36.,
            palette,
            cx.listener(move |this, _, _, cx| this.set_full(!full, cx)),
        );
        let insets = if full {
            self.insets
        } else {
            Default::default()
        };
        // All have to fit beside the one that resizes, on phones too.
        let room = size.width - px(16. + insets.left + insets.right + 36.);
        let button = match full {
            true => fitting(self.count_controls(cx), room / px(1.)),
            false => 40.,
        };
        Some(
            div()
                .id("call-stage")
                .debug_selector(|| "call-stage".into())
                .occlude()
                .flex()
                .flex_col()
                .size_full()
                .gap_2()
                .bg(palette.rail)
                .pt(px(8. + insets.top))
                .pb(px(12. + insets.bottom))
                .pl(px(8. + insets.left))
                .pr(px(8. + insets.right))
                .when(!full, |d| d.border_b_1().border_color(palette.border))
                .child(
                    div()
                        .relative()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .gap_2()
                        .children(rows)
                        .when(people.is_empty(), |d| {
                            d.items_center().justify_center().child(
                                div().t_body().text_color(palette.muted_foreground).child(
                                    match call.phase {
                                        Phase::On => "Nobody else is here yet.".to_owned(),
                                        _ => stands.clone(),
                                    },
                                ),
                            )
                        })
                        .children(own),
                )
                .children(call.problem().map(|problem| {
                    div()
                        .flex_none()
                        .text_center()
                        .t_small()
                        .text_color(palette.warning)
                        .child(problem)
                }))
                // Beside the buttons there is no room.
                .when(tells && self.narrow, |d| d.child(told(true)))
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .child(
                            // As wide as what is after the buttons, which
                            // padding here would make it wider than.
                            div()
                                .flex_1()
                                .min_w_0()
                                .when(tells && !self.narrow, |d| d.child(told(false).pl_2())),
                        )
                        .children(self.controls(button, palette, cx))
                        .child(div().flex().flex_1().justify_end().child(resize)),
                )
                .into_any_element(),
        )
    }
}

/// How large this many round buttons can be, with a quarter of that between
/// them.
fn fitting(buttons: usize, room: f32) -> f32 {
    let buttons = buttons as f32;
    (room / (buttons + (buttons - 1.) * 0.25))
        .clamp(32., 52.)
        .floor()
}

/// Over how many columns to spread this many people.
fn columns(people: usize, tall: bool) -> usize {
    let side = (people as f32).sqrt();
    match tall {
        true if people <= 3 => 1,
        true => side.floor() as usize,
        false => side.ceil() as usize,
    }
}

/// The same where none of them has a picture and the messages need the
/// height.
fn flat_columns(people: usize) -> usize {
    ((people as f32).sqrt() * 1.6).ceil().max(5.) as usize
}

#[cfg(any(test, feature = "demo"))]
impl CallView {
    /// Shows these pictures rather than those of a call.
    pub(super) fn demo(&mut self, theirs: VideoFrame, own: VideoFrame, id: &str) {
        self.ticker = Some(Task::ready(()));
        self.seconds = 83;
        self.own.picture = render_image(own);
        let theirs = Shown {
            picture: render_image(theirs),
            last: None,
        };
        self.theirs.insert((id.to_owned(), false), theirs);
    }
}

impl Render for CallView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::get(cx);
        div().size_full().children(match self.place {
            Place::Bar => self.render_bar(&palette, cx),
            Place::Stage | Place::Full => self.render_stage(&palette, window, cx),
        })
    }
}

impl CaelumApp {
    /// Where the call shows now, if there is one.
    pub(super) fn place_call(&mut self, narrow: bool, cx: &mut Context<Self>) -> Option<Place> {
        let chat = self.chat.read(cx);
        let call = chat.calls.current.as_ref()?;
        let above = !narrow
            && !self.adding_account
            && chat.is_open(&call.account, &call.conversation)
            && chat.thread_list.is_none()
            && chat.search.is_none();
        let full = self.call.read(cx).full;
        let place = match full {
            Some(true) => Place::Full,
            None if narrow => Place::Full,
            _ if above => Place::Stage,
            _ => Place::Bar,
        };
        let insets = self.hooks.safe_area();
        self.call.update(cx, |view, _| {
            view.place = place;
            view.narrow = narrow;
            view.insets = insets;
        });
        Some(place)
    }

    /// The call covers the rest of the window.
    pub(super) fn call_fills(&self, cx: &App) -> bool {
        self.chat.read(cx).calls.current.is_some() && self.call.read(cx).place == Place::Full
    }

    pub(super) fn render_call_bar(&self) -> impl IntoElement {
        div().flex_none().w_full().child(self.call.clone())
    }

    /// The call above the messages of its conversation.
    pub(super) fn render_call_stage(&self, cx: &App) -> Option<AnyElement> {
        let chat = self.chat.read(cx);
        let call = chat.calls.current.as_ref()?;
        let view = self.call.read(cx);
        if view.place != Place::Stage || !chat.is_open(&call.account, &call.conversation) {
            return None;
        }
        Some(
            div()
                .flex_none()
                .w_full()
                .map(|d| match view.has_pictures(cx) {
                    true => d.h(relative(0.55)),
                    false => {
                        let people = chat.in_call().len();
                        let rows = people.div_ceil(flat_columns(people)).max(1);
                        d.h(px(SMALL_STAGE + (rows - 1) as f32 * SMALL_ROW))
                            .max_h(relative(0.7))
                    }
                })
                .child(self.call.clone())
                .into_any_element(),
        )
    }

    /// Offers to join the call that goes on in the open conversation.
    pub(super) fn render_ongoing_call(
        &self,
        palette: &Palette,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let names = self.chat.read(cx).ongoing_call();
        let text = match names {
            [] => return None,
            [one] => format!("{one} is in a call."),
            [one, two] => format!("{one} and {two} are in a call."),
            [one, two, more @ ..] => {
                let others = if more.len() == 1 { "other" } else { "others" };
                format!("{one}, {two} and {} {others} are in a call.", more.len())
            }
        };
        let join = self.offers_calls(cx).then(|| {
            button(
                "call-join",
                "Join",
                ButtonKind::Primary,
                palette,
                cx.listener(|this, _, _, cx| this.call(false, false, cx)),
            )
            .into_any_element()
        });
        Some(
            notice(
                Tone::Action,
                Icon::Phone,
                text,
                join.into_iter().collect(),
                palette,
            )
            .into_any_element(),
        )
    }

    pub(super) fn render_call_full(&self) -> impl IntoElement {
        div().absolute().inset_0().child(self.call.clone())
    }

    /// Those who call, over everything else.
    pub(super) fn render_ringing(
        &self,
        palette: &Palette,
        insets: crate::Insets,
        cx: &Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let chat = self.chat.read(cx);
        if chat.calls.ringing.is_empty() {
            return None;
        }
        let busy = chat.calls.current.is_some();
        let cards = chat
            .calls
            .ringing
            .iter()
            .map(|ringing| self.render_caller(ringing, busy, palette, cx));
        Some(
            div()
                .absolute()
                .top(px(insets.top + 12.))
                .left(px(insets.left))
                .right(px(insets.right))
                .flex()
                .flex_col()
                .items_center()
                .gap_2()
                .px_3()
                .children(cards),
        )
    }

    fn render_caller(
        &self,
        ringing: &Ringing,
        busy: bool,
        palette: &Palette,
        cx: &Context<Self>,
    ) -> AnyElement {
        let chat = self.chat.read(cx);
        let account = chat.account(&ringing.account);
        let call = &ringing.call;
        let conversation = account.and_then(|a| a.conversations.get(&call.conversation));
        let picture = account
            .zip(conversation)
            .and_then(|(a, c)| a.avatar_image(c.avatar.as_deref()));
        let kind = match (call.video, call.group) {
            (true, _) => "Video call",
            (false, _) => "Voice call",
        };
        let under = match conversation.filter(|_| call.group) {
            Some(conversation) => format!("{kind} in {}", conversation.name),
            None => kind.to_owned(),
        };
        let action = |id: &str| gpui::ElementId::Name(format!("{id}-{}", call.call.0).into());
        let (answer, film, decline) = (call.call.clone(), call.call.clone(), call.call.clone());
        div()
            .id(action("caller"))
            .occlude()
            .flex()
            .flex_col()
            .gap_3()
            .w_full()
            .max_w(px(400.))
            .p_4()
            .rounded(px(12.))
            .bg(palette.elevated)
            .border_1()
            .border_color(palette.border)
            .shadow(palette.popover_shadow())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(avatar_or_image(
                        picture,
                        &call.conversation.0,
                        &call.from,
                        44.,
                        palette,
                    ))
                    .child(super::header::title_lines(
                        call.from.clone(),
                        Some(under),
                        palette,
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .justify_end()
                    .gap_2()
                    .child(button(
                        action("call-decline"),
                        "Decline",
                        ButtonKind::Danger,
                        palette,
                        cx.listener(move |this, _, _, cx| {
                            this.chat
                                .update(cx, |chat, cx| chat.decline_call(&decline, cx));
                        }),
                    ))
                    .when(call.video, |d| {
                        d.child(icon_label_button(
                            action("call-answer-video"),
                            Icon::Video,
                            "With video",
                            ButtonKind::Secondary,
                            palette,
                            cx.listener(move |this, _, window, cx| {
                                this.answer(&film, true, window, cx)
                            }),
                        ))
                    })
                    .child(icon_label_button(
                        action("call-answer"),
                        Icon::Phone,
                        if busy { "Hang up and answer" } else { "Answer" },
                        ButtonKind::Primary,
                        palette,
                        cx.listener(move |this, _, window, cx| {
                            this.answer(&answer, false, window, cx)
                        }),
                    )),
            )
            .into_any_element()
    }

    /// Takes a call, and shows its conversation.
    fn answer(
        &mut self,
        id: &caelum_core::CallId,
        video: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.leave_timeline(window, cx);
        self.chat.update(cx, |chat, cx| {
            chat.answer_call(id, video, cx);
            chat.show_call(cx);
        });
        self.sync_timeline(cx);
    }

    /// Calls who the open conversation is with.
    pub(super) fn call(&mut self, video: bool, legacy: bool, cx: &mut Context<Self>) {
        self.stop_audio(cx);
        self.chat
            .update(cx, |chat, cx| chat.start_call(video, legacy, cx));
    }

    /// Whether the open conversation offers to call.
    pub(super) fn offers_calls(&self, cx: &App) -> bool {
        let chat = self.chat.read(cx);
        let open = chat
            .active_account
            .as_ref()
            .zip(chat.active_conversation.as_ref());
        chat.calls.current.is_none()
            && open.is_some_and(|(account, conversation)| chat.can_call(account, conversation))
    }
}

#[cfg(test)]
mod tests {
    use super::{columns, fitting, flat_columns};

    #[test]
    fn the_buttons_fit_on_a_phone() {
        assert_eq!(fitting(3, 1000.), 52.);
        assert_eq!(fitting(5, 360. - 52.), 51.);
        assert_eq!(fitting(6, 360. - 52.), 42.);
        assert_eq!(fitting(6, 320. - 52.), 36.);
    }

    #[test]
    fn people_fill_the_window() {
        let wide: Vec<usize> = (1..=9).map(|n| columns(n, false)).collect();
        assert_eq!(wide, [1, 2, 2, 2, 3, 3, 3, 3, 3]);
        let tall: Vec<usize> = (1..=9).map(|n| columns(n, true)).collect();
        assert_eq!(tall, [1, 1, 1, 2, 2, 2, 2, 2, 3]);
        let rows = |n: usize| n.div_ceil(flat_columns(n));
        assert_eq!([rows(5), rows(6), rows(10), rows(25)], [1, 2, 2, 4]);
    }
}
