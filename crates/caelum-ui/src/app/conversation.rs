// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! The conversation being shown: its header, banners, messages and composer,
//! laid out in a column, with its details or members beside it.

use std::time::Duration;

use super::info::Info;
use super::open::Panel;
use caelum_core::{
    ContactStatus, Conversation, ConversationDetails, ConversationKind, DeviceTrust, IdentityTrust,
    Protocol, Voice,
};
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, Context, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, list,
};

use super::{
    CaelumApp, MEMBERS_LAYOUT, MenuKind,
    header::{beside_title, title_lines},
};
use crate::icons::{Icon, icon};
use crate::layout::Edge as _;
use crate::motion::HoverFadeExt as _;
use crate::theme::space;
use crate::theme::{Palette, Type as _};
use crate::widgets::{
    Button, ButtonKind, Tone, badge, button, button_inset, empty_state, icon_button_in, notice,
    target_size,
};
use crate::zoom;
use crate::zoom::px;

impl CaelumApp {
    /// Under a conversation's header: an invitation to answer, the user's
    /// own request to join, the contact's request to add the user, or an
    /// offer to add them (XMPP).
    /// `own_verified` says whether this device may verify other people.
    pub(super) fn render_contact_banner(
        &self,
        conversation: &Conversation,
        own_verified: bool,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        // The details, where they are open, ask themselves.
        let asked_in_details = self.open.show_details && !conversation.pending();
        let (tone, mark, text, actions) = if self.open.confirm_leave && !asked_in_details {
            let elsewhere = if self.chat.read(cx).capabilities().leaves_everywhere {
                " Your other devices leave it too."
            } else {
                ""
            };
            (
                Tone::Warning,
                Icon::DoorOpen,
                format!(
                    "Leave {}? You will stop getting its messages.{elsewhere}",
                    conversation.name
                ),
                vec![
                    button(
                        "leave-cancel",
                        "Cancel",
                        ButtonKind::Outline,
                        palette,
                        cx.listener(|this, _, _, cx| {
                            this.open.confirm_leave = false;
                            cx.notify();
                        }),
                    ),
                    button(
                        "leave-confirm",
                        "Leave",
                        ButtonKind::Danger,
                        palette,
                        cx.listener(|this, _, _, cx| {
                            this.open.confirm_leave = false;
                            this.chat.update(cx, |chat, _| chat.leave_conversation());
                        }),
                    ),
                ],
            )
        } else if let Some(invite) = &conversation.invite {
            let answer = |accept: bool| {
                cx.listener(move |this: &mut Self, _, _, cx| {
                    this.chat.update(cx, |chat, _| chat.answer_invite(accept))
                })
            };
            let direct = conversation.kind == ConversationKind::Direct;
            let text = match (&invite.inviter, direct) {
                (Some(inviter), true) => format!("{inviter} wants to chat with you."),
                (None, true) => format!("{} wants to chat with you.", conversation.name),
                (Some(inviter), false) => {
                    format!("{inviter} invited you to join {}.", conversation.name)
                }
                (None, false) => format!("You are invited to join {}.", conversation.name),
            };
            (
                Tone::Action,
                Icon::Inbox,
                text,
                vec![
                    button(
                        "invite-decline",
                        "Decline",
                        ButtonKind::Outline,
                        palette,
                        answer(false),
                    ),
                    button(
                        "invite-accept",
                        if direct { "Accept" } else { "Join" },
                        ButtonKind::Primary,
                        palette,
                        answer(true),
                    ),
                ],
            )
        } else if conversation.knocked {
            (
                Tone::Info,
                Icon::DoorOpen,
                format!(
                    "You asked to join {}. You can read and write here once a member lets you in.",
                    conversation.name
                ),
                vec![button(
                    "knock-cancel",
                    "Cancel request",
                    ButtonKind::Outline,
                    palette,
                    cx.listener(|this, _, _, cx| {
                        this.chat.update(cx, |chat, _| chat.leave_conversation());
                    }),
                )],
            )
        } else if conversation.contact_request {
            let answer = |accept: bool| {
                cx.listener(move |this: &mut Self, _, _, cx| {
                    this.chat
                        .update(cx, |chat, _| chat.answer_contact_request(accept))
                })
            };
            (
                Tone::Action,
                Icon::UserPlus,
                format!(
                    "{} wants to add you as a contact. If you accept, they can see when you’re online.",
                    conversation.id.0
                ),
                vec![
                    button(
                        "contact-decline",
                        "Decline",
                        ButtonKind::Outline,
                        palette,
                        answer(false),
                    ),
                    button(
                        "contact-accept",
                        "Accept",
                        ButtonKind::Primary,
                        palette,
                        answer(true),
                    ),
                ],
            )
        } else if let Some(peer) = conversation
            .peer
            .as_ref()
            .filter(|p| p.trust == IdentityTrust::Changed)
        {
            (
                Tone::Warning,
                Icon::ShieldAlert,
                format!(
                    "{}'s identity changed since you verified them. Verify them again, or \
                     withdraw the verification to keep chatting unverified.",
                    conversation.name
                ),
                self.identity_actions(peer, &conversation.name, own_verified, palette, cx),
            )
        } else if conversation.contact == Some(ContactStatus::NotAdded) {
            let address = conversation.id.0.clone();
            (
                Tone::Info,
                Icon::UserPlus,
                format!("{} is not in your contacts.", conversation.name),
                vec![button(
                    "contact-add",
                    "Add contact",
                    ButtonKind::Secondary,
                    palette,
                    cx.listener(move |this, _, _, cx| {
                        let address = address.clone();
                        this.chat.update(cx, |chat, _| chat.add_contact(address))
                    }),
                )],
            )
        } else {
            return None;
        };
        Some(
            notice(
                tone,
                mark,
                text,
                actions.into_iter().map(|b| b.into_any_element()).collect(),
                palette,
            )
            .into_any_element(),
        )
    }

    /// The open conversation's notification level, to choose from, in a
    /// strip under its header.
    pub(super) fn render_notify(
        &self,
        conversation: &Conversation,
        protocol: Protocol,
        palette: &Palette,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        div()
            .id("notify-panel")
            .flex()
            .flex_col()
            .flex_none()
            .gap_1()
            .px_4()
            .py_2()
            .border_b_1()
            .border_color(palette.border)
            .bg(palette.surface)
            .child(
                div()
                    .flex()
                    .items_center()
                    // The close button under the header's last one.
                    .icon_at_end()
                    .child(
                        div()
                            .flex_1()
                            .t_small()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette.foreground)
                            .child("Notifications"),
                    )
                    .child(icon_button_in(
                        "notify-close",
                        Icon::X,
                        16.,
                        palette.muted_foreground,
                        "Close",
                        palette,
                        cx.listener(|this, _, _, cx| {
                            this.open.panel = None;
                            cx.notify();
                        }),
                    )),
            )
            .child(self.notify_choices(conversation, protocol, palette, cx))
    }

    pub(super) fn render_chat(
        &self,
        palette: &Palette,
        narrow: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let chat = self.chat.read(cx);
        let Some(account) = chat.active() else {
            return self
                .render_placeholder(palette, false, cx)
                .into_any_element();
        };
        let Some(conversation) = chat
            .active_conversation
            .as_ref()
            .and_then(|id| account.conversations.get(id))
            .cloned()
        else {
            return self
                .render_placeholder(palette, true, cx)
                .into_any_element();
        };
        let details = account.details.get(&conversation.id).cloned();
        let protocol = account.protocol;
        let pending = conversation.pending();
        if self.open.show_details && !pending {
            let info = self.render_info(
                &Info {
                    conversation: &conversation,
                    details: details.as_ref(),
                    protocol,
                    palette,
                },
                narrow,
                window,
                cx,
            );
            use gpui::AnimationExt as _;
            if narrow {
                // On phones the details slide in over the conversation.
                return div()
                    .relative()
                    .size_full()
                    .child(info)
                    .with_animation(
                        gpui::ElementId::Name(format!("info-open-{}", conversation.id).into()),
                        gpui::Animation::new(Duration::from_millis(220))
                            .with_easing(crate::motion::ease_out),
                        |d, t| d.opacity(0.4 + 0.6 * t).left(px(48. * (1. - t))),
                    )
                    .into_any_element();
            }
            // Beside the conversation, the details panel eases in from the
            // right edge.
            let info = div()
                .relative()
                .flex_none()
                .h_full()
                .child(info)
                .with_animation(
                    gpui::ElementId::Name(format!("info-open-{}", conversation.id).into()),
                    gpui::Animation::new(Duration::from_millis(200))
                        .with_easing(crate::motion::ease_out),
                    |d, t| d.opacity(t).left(px(24. * (1. - t))),
                );
            let pane = self.render_chat_column(
                &conversation,
                details.as_ref(),
                palette,
                narrow,
                window,
                cx,
            );
            return switch_fade(
                &conversation.id,
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .child(pane)
                    .child(info),
            );
        }
        let pane =
            self.render_chat_column(&conversation, details.as_ref(), palette, narrow, window, cx);
        if narrow {
            // On phones the conversation slides in over the list.
            use gpui::AnimationExt as _;
            return div()
                .relative()
                .size_full()
                .child(pane)
                .with_animation(
                    gpui::ElementId::Name(format!("chat-open-{}", conversation.id).into()),
                    gpui::Animation::new(Duration::from_millis(220))
                        .with_easing(crate::motion::ease_out),
                    |d, t| d.opacity(0.4 + 0.6 * t).left(px(48. * (1. - t))),
                )
                .into_any_element();
        }
        let members = self
            .members_shown(zoom::viewport_width(window), cx)
            .then(|| self.panes.members());
        switch_fade(
            &conversation.id,
            div()
                .flex()
                .flex_1()
                .min_w_0()
                .h_full()
                .child(pane)
                .children(members),
        )
    }

    /// Whether the member list shows beside the open conversation, in a
    /// window `width` wide.
    pub(super) fn members_shown(&self, width: f32, cx: &gpui::App) -> bool {
        if width < MEMBERS_LAYOUT || !self.show_members || self.open.show_details {
            return false;
        }
        let chat = self.chat.read(cx);
        chat.thread.is_none()
            && chat
                .active()
                .zip(chat.active_conversation.as_ref())
                .and_then(|(account, id)| account.conversations.get(id))
                .is_some_and(|c| c.kind == ConversationKind::Group && !c.pending())
    }

    /// The conversation: header, banners, messages and composer; or the list
    /// of its threads, or a search of it, in their place.
    pub(super) fn render_chat_column(
        &self,
        conversation: &Conversation,
        details: Option<&ConversationDetails>,
        palette: &Palette,
        narrow: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let chat = self.chat.read(cx);
        let Some(account) = chat.active() else {
            return div().into_any_element();
        };
        if let Some(list) = &chat.thread_list {
            return self.render_threads(conversation, list, narrow, palette, cx);
        }
        if let Some(search) = &chat.search {
            return self.render_search(conversation, search, palette, window, cx);
        }
        // Until the user answers an invitation, or is let in, there is
        // nothing to show or send.
        let pending = conversation.pending();
        let in_thread = chat.thread.is_some();
        let own_verified = account
            .encryption
            .is_some_and(|e| e.device == DeviceTrust::Verified);
        let typing = chat.active_timeline().and_then(|t| typing_line(&t.typing));
        let room = details
            .and_then(|d| d.room.as_ref())
            .filter(|_| !in_thread && !pending);
        let voice = details.map(|d| d.voice).unwrap_or_default();
        let drop_wash = palette.brand_wash;
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .h_full()
            .bg(palette.background)
            // Files dragged here from the desktop are attached when dropped.
            .when(!pending && voice == Voice::Granted, |d| {
                d.drag_over::<gpui::ExternalPaths>(move |style, _, _, _| style.bg(drop_wash))
                    .on_drop(cx.listener(|this, paths: &gpui::ExternalPaths, _, cx| {
                        this.attach_paths(paths.paths(), cx)
                    }))
            })
            .child(self.render_header(conversation, details, palette, narrow, window, cx))
            .children(self.render_call_stage(cx))
            .children(self.render_ongoing_call(palette, cx))
            .children(self.render_contact_banner(conversation, own_verified, palette, cx))
            .children(self.render_identity_changes(conversation, own_verified, palette, cx))
            .children(self.render_live_share(palette, cx))
            .children(self.render_room_banners(room, palette, cx))
            .children(self.render_panels(conversation, own_verified, palette, cx))
            .child(self.panes.timeline())
            .children(typing.map(|typing| self.render_typing(typing, palette, cx)))
            .when(!pending, |d| match voice {
                Voice::Granted => d.child(self.render_composer(palette, window, cx)),
                _ => d.child(self.render_voiceless(voice, palette, cx)),
            })
            .into_any_element()
    }

    /// In place of the composer where the user may only read, how to ask for
    /// more.
    fn render_voiceless(
        &self,
        voice: Voice,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let asked = voice == Voice::Asked;
        let text = if asked {
            "You asked to write here. A moderator decides."
        } else {
            "You can only read in this room."
        };
        let ask = (!asked).then(|| {
            button(
                "ask-to-write",
                "Ask to write",
                ButtonKind::Secondary,
                palette,
                cx.listener(|this, _, _, cx| {
                    this.chat.update(cx, |chat, _| {
                        chat.send_open(caelum_core::RoomCommand::AskToWrite)
                    });
                }),
            )
            .into_any_element()
        });
        div()
            .pb(px(self.hooks.keyboard_height()))
            .child(
                notice(
                    Tone::Info,
                    Icon::Eye,
                    text.to_owned(),
                    ask.into_iter().collect(),
                    palette,
                )
                // At the pane's foot, its line is on the messages' side.
                .border_b_0()
                .border_t_1(),
            )
            .into_any_element()
    }

    /// The panel between the header and the messages, if one is open.
    fn render_panels(
        &self,
        conversation: &Conversation,
        own_verified: bool,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let chat = self.chat.read(cx);
        let (Some(account), Some(panel)) = (chat.active(), self.open.panel) else {
            return Vec::new();
        };
        let protocol = account.protocol;
        match panel {
            Panel::Notify if conversation.pending() => Vec::new(),
            Panel::Notify => vec![
                self.render_notify(conversation, protocol, palette, cx)
                    .into_any_element(),
            ],
            Panel::Security => {
                let own_id = account.user_id.clone();
                let security = chat.open_security().cloned().map(|security| {
                    self.render_encryption(
                        security,
                        &conversation.name,
                        conversation.kind == ConversationKind::Group,
                        &own_id,
                        palette,
                        cx,
                    )
                    .into_any_element()
                });
                let identity = conversation.peer.as_ref().map(|peer| {
                    self.render_identity(peer, &conversation.name, own_verified, palette, cx)
                        .into_any_element()
                });
                security.into_iter().chain(identity).collect()
            }
        }
    }

    /// The open conversation's messages, for their pane.
    pub(super) fn render_open_timeline(
        &self,
        palette: &Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let chat = self.chat.read(cx);
        let open = chat.active_conversation.as_ref()?;
        let conversation = chat.active()?.conversations.get(open)?.clone();
        Some(
            self.render_timeline(&conversation, palette, window, cx)
                .into_any_element(),
        )
    }

    /// The messages, and what floats over them.
    fn render_timeline(
        &self,
        conversation: &Conversation,
        palette: &Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let emoji_shown = crate::motion::presence(
            "emoji-picker",
            self.open.emoji.is_some(),
            Duration::from_millis(200),
            window,
            cx,
        );
        let pending = conversation.pending();
        let timeline = self.chat.read(cx).active_timeline();
        let loading = timeline.is_some_and(|t| t.loading_older);
        let at_start = timeline.is_some_and(|t| t.at_start);
        let empty = timeline.is_none_or(|t| t.is_empty());
        div()
            .relative()
            .flex_1()
            .min_h_0()
            .child(
                list(
                    self.messages.list.clone(),
                    cx.processor(|this, ix: usize, _window, cx| this.render_message(ix, cx)),
                )
                .size_full()
                // Space between the newest message and the composer.
                .pb_4(),
            )
            .when(loading && !pending, |d| d.child(loading_history(palette)))
            .when(empty && !loading && !pending, |d| {
                d.child(self.render_nothing_yet(conversation, at_start, palette))
            })
            .when(self.messages.away_from_end && !empty, |d| {
                d.child(self.render_jump_to_end(palette, cx))
            })
            .when_some(emoji_shown, |d, shown| {
                let closing = self.open.emoji.is_none();
                let scrim = palette.scrim;
                d.child(
                    div()
                        .id("emoji-scrim")
                        .absolute()
                        .inset_0()
                        .bg(scrim.opacity(scrim.a * shown * 0.5))
                        .when(!closing, |d| {
                            d.occlude().on_mouse_down(
                                gpui::MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.open.emoji = None;
                                    cx.notify();
                                }),
                            )
                        }),
                )
                .child(self.render_emoji_picker(palette, shown, window, cx))
            })
    }

    /// What stands in for messages when there are none to show.
    fn render_nothing_yet(
        &self,
        conversation: &Conversation,
        at_start: bool,
        palette: &Palette,
    ) -> gpui::Div {
        let (glyph, title, text) = nothing_yet(conversation, at_start);
        div()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .child(empty_state(glyph, title, text, Vec::new(), palette))
    }

    fn render_jump_to_end(&self, palette: &Palette, cx: &Context<Self>) -> gpui::Div {
        let missed = self.messages.missed;
        div().absolute().bottom_3().right_4().child(
            div()
                .relative()
                .child(
                    icon_button_in(
                        "jump-to-latest",
                        Icon::ArrowDown,
                        18.,
                        palette.foreground,
                        "Jump to the newest message",
                        palette,
                        cx.listener(|this, _, _, cx| {
                            this.messages.jump_to_end();
                            cx.notify();
                        }),
                    )
                    .size(target_size(36.))
                    .rounded(px(10.))
                    .colors(palette.elevated, palette.fill_selected)
                    .border_1()
                    .border_color(palette.border)
                    .shadow(palette.popover_shadow()),
                )
                .when(missed > 0, |d| {
                    d.child(div().absolute().top(px(-6.)).right(px(-4.)).child(badge(
                        missed.min(99).to_string(),
                        palette.primary,
                        palette.primary_foreground,
                    )))
                }),
        )
    }

    /// "Kofi is typing" with three dots that pulse, in a small bubble where
    /// the next message will show.
    pub(super) fn render_typing(
        &self,
        typing: String,
        palette: &Palette,
        cx: &Context<Self>,
    ) -> AnyElement {
        use gpui::AnimationExt as _;
        let still = cx.reduce_motion();
        let dots = (0..3u32).map(|i| {
            let dot = div()
                .size(px(5.))
                .rounded_full()
                .bg(palette.muted_foreground);
            if still {
                dot.into_any_element()
            } else {
                dot.with_animation(
                    ("typing-dot", i),
                    gpui::Animation::new(Duration::from_millis(1200)).repeat(),
                    move |d, t| {
                        // Each dot brightens in turn.
                        let phase = (t * 3. - i as f32).rem_euclid(3.);
                        let lit = if phase < 1. {
                            1. - (phase - 0.5).abs() * 2.
                        } else {
                            0.
                        };
                        d.opacity(0.35 + 0.65 * lit)
                    },
                )
                .into_any_element()
            }
        });
        div()
            .flex_none()
            .flex()
            .items_center()
            .gap_2()
            .px_4()
            .h(px(22.))
            .child(div().flex().items_center().gap(px(3.)).children(dots))
            .child(
                div()
                    .truncate()
                    .t_meta()
                    .text_color(palette.muted_foreground)
                    .child(typing),
            )
            .into_any_element()
    }

    pub(super) fn render_threads(
        &self,
        conversation: &Conversation,
        list: &crate::state::ThreadList,
        narrow: bool,
        palette: &Palette,
        cx: &Context<Self>,
    ) -> AnyElement {
        let hover = palette.accent;
        let entries = list
            .entries
            .iter()
            .enumerate()
            .map(|(ix, entry)| {
                let root = entry.root.clone();
                let replies = match entry.summary.replies {
                    1 => "1 reply".to_string(),
                    n => format!("{n} replies"),
                };
                let unread = conversation
                    .thread_unread
                    .get(&entry.root)
                    .copied()
                    .or((entry.unread > 0).then_some(entry.unread));
                Button::new(("thread-entry", ix))
                    .hover_fade(gpui::transparent_black(), hover)
                    .accessibility_label(format!("{} · {} · {replies}", entry.sender, entry.body))
                    .w_full()
                    .flex()
                    .flex_col()
                    .items_start()
                    .gap_1()
                    .px_4()
                    .py_3()
                    .border_b_1()
                    .border_color(palette.border)
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_thread(root.clone(), window, cx)
                    }))
                    .child(
                        div()
                            .flex()
                            .w_full()
                            .items_end()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .truncate()
                                    .t_name()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(entry.sender.clone()),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .t_meta()
                                    // Its baseline on the name's.
                                    .line_height(px(16.))
                                    .text_color(palette.muted_foreground)
                                    .child(replies),
                            )
                            .when_some(unread, |d, n| {
                                d.child(badge(
                                    n.to_string(),
                                    palette.primary,
                                    palette.primary_foreground,
                                ))
                            }),
                    )
                    .child(div().truncate().w_full().t_body().child(entry.body.clone()))
                    .when_some(entry.summary.latest.as_ref(), |d, (sender, body)| {
                        d.child(
                            div()
                                .truncate()
                                .w_full()
                                .t_small()
                                .text_color(palette.muted_foreground)
                                .child(format!("{sender} · {body}")),
                        )
                    })
            })
            .collect::<Vec<_>>();
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(palette.background)
            .text_color(palette.foreground)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .h(px(space::HEADER))
                    .pl(button_inset())
                    .pr_2()
                    .flex_none()
                    .border_b_1()
                    .border_color(palette.border)
                    .child(icon_button_in(
                        "back",
                        Icon::ArrowLeft,
                        18.,
                        palette.muted_foreground,
                        "Back to the conversation",
                        palette,
                        cx.listener(|this, _, window, cx| this.back(window, cx)),
                    ))
                    // Laid out as an open thread's header.
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .px_2()
                            .min_w_0()
                            .map(|d| if narrow { d.flex_1() } else { d.flex_none() })
                            .child(icon(Icon::MessagesSquare, 20., palette.faint).flex_none())
                            .child(title_lines(
                                "Threads".to_owned(),
                                narrow.then(|| conversation.name.clone()),
                                palette,
                            )),
                    )
                    .when(!narrow, |d| {
                        d.child(beside_title(conversation.name.clone(), palette))
                    }),
            )
            .child(
                div()
                    .id("thread-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .children(entries)
                    .when(list.loading, |d| {
                        d.child(div().p_4().t_small().child("Loading threads…"))
                    })
                    .when(
                        list.entries.is_empty()
                            && !list.loading
                            && !list.more
                            && list.error.is_none(),
                        |d| {
                            d.child(div().flex().justify_center().pt_10().child(empty_state(
                                Icon::MessagesSquare,
                                "No threads yet",
                                "Choose Thread on a message to start one.",
                                Vec::new(),
                                palette,
                            )))
                        },
                    )
                    .when_some(list.error.as_ref(), |d, _| {
                        d.child(
                            div()
                                .p_4()
                                .t_small()
                                .text_color(palette.destructive)
                                .child("Couldn’t load threads."),
                        )
                    })
                    .when(list.more && !list.loading, |d| {
                        d.child(div().px_4().py_3().child(button(
                            "more-threads",
                            if list.error.is_some() {
                                "Try again"
                            } else {
                                "Load more threads"
                            },
                            ButtonKind::Secondary,
                            palette,
                            cx.listener(|this, _, _, cx| {
                                this.chat.update(cx, |chat, cx| chat.list_threads(true, cx));
                            }),
                        )))
                    }),
            )
            .into_any_element()
    }

    /// The pane where a conversation would be: what to do to see one.
    pub(super) fn render_placeholder(
        &self,
        palette: &Palette,
        signed_in: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let shortcut = if cfg!(target_os = "macos") {
            "⌘K"
        } else {
            "Ctrl+K"
        };
        let anchor = crate::widgets::Anchor::default();
        let (glyph, title, text, actions) = if signed_in {
            (
                Icon::MessagesSquare,
                "Pick a conversation".to_owned(),
                format!(
                    "Choose one on the left, or press {shortcut} to find one by name. \
                     Alt+↑ and Alt+↓ move through the list."
                ),
                vec![
                    button(
                        "placeholder-new",
                        "New conversation",
                        ButtonKind::Primary,
                        palette,
                        cx.listener({
                            let anchor = anchor.clone();
                            move |this, _, _, cx| {
                                this.toggle_menu(MenuKind::NewChat, anchor.bounds(), cx)
                            }
                        }),
                    )
                    .child(anchor.mark())
                    .into_any_element(),
                    button(
                        "placeholder-find",
                        format!("Find ({shortcut})"),
                        ButtonKind::Outline,
                        palette,
                        cx.listener(|this, _, window, cx| this.open_switcher(window, cx)),
                    )
                    .into_any_element(),
                ],
            )
        } else {
            (
                Icon::UserPlus,
                "No account yet".to_owned(),
                "Add an account to start chatting.".to_owned(),
                Vec::new(),
            )
        };
        div()
            .flex_1()
            .h_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(palette.background)
            .child(empty_state(glyph, title, text, actions, palette))
    }
}

/// On desktop, a conversation chosen from the list fades in over where the
/// last one was. Keyed by the conversation, so opening its details beside
/// it does not fade it again.
pub(super) fn switch_fade(id: &caelum_core::ConversationId, pane: gpui::Div) -> AnyElement {
    use gpui::AnimationExt as _;
    pane.with_animation(
        gpui::ElementId::Name(format!("chat-switch-{id}").into()),
        gpui::Animation::new(Duration::from_millis(160)).with_easing(crate::motion::ease_out),
        |d, t| d.opacity(0.25 + 0.75 * t),
    )
    .into_any_element()
}

/// "Ana is typing…" for the people typing, or `None` when nobody is.
pub(super) fn typing_line(users: &[String]) -> Option<String> {
    Some(match users {
        [] => return None,
        [one] => format!("{one} is typing…"),
        [one, two] => format!("{one} and {two} are typing…"),
        [one, two, three] => format!("{one}, {two} and {three} are typing…"),
        _ => "Several people are typing…".to_owned(),
    })
}

/// Says that older messages are on their way, over the newer ones.
fn loading_history(palette: &Palette) -> gpui::Div {
    div()
        .absolute()
        .top_2()
        .left_0()
        .right_0()
        .flex()
        .justify_center()
        .child(
            // Floats over the messages, so it stands apart from
            // them rather than mixing with their text.
            div()
                .flex()
                .items_center()
                .gap_2()
                .px_3()
                .py_1()
                .rounded_full()
                .bg(palette.elevated)
                .border_1()
                .border_color(palette.border)
                .shadow(palette.popover_shadow())
                .t_meta()
                .text_color(palette.muted_foreground)
                .child(icon(Icon::Loader, 12., palette.muted_foreground))
                .child("Loading history…"),
        )
}

/// The words, and their icon, for a conversation without messages.
fn nothing_yet(conversation: &Conversation, at_start: bool) -> (Icon, String, String) {
    let name = &conversation.name;
    if conversation.contact_request {
        (
            Icon::MessageCircle,
            "No messages yet".to_owned(),
            format!("Answer {name}'s request above, or say hello first."),
        )
    } else if at_start {
        (
            Icon::MessageCircle,
            format!("This is the start of {name}"),
            if conversation.kind == ConversationKind::Group {
                "Say hello, or share something with the room.".to_owned()
            } else {
                format!("Messages you send to {name} show here.")
            },
        )
    } else {
        (
            Icon::Loader,
            "Loading messages".to_owned(),
            "They show here in a moment.".to_owned(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_conversation_says_why() {
        let mut ana = Conversation::new("ana@example.org", "Ana", ConversationKind::Direct);
        assert_eq!(nothing_yet(&ana, false).1, "Loading messages");
        assert_eq!(nothing_yet(&ana, true).1, "This is the start of Ana");
        ana.contact_request = true;
        assert!(
            nothing_yet(&ana, false)
                .2
                .starts_with("Answer Ana's request")
        );
    }
}
