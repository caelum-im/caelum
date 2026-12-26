// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! A conversation's details: who it is, who is in it, how it notifies,
//! how it is encrypted, what the user may change and how to leave it. A
//! panel beside the timeline on wide windows, a screen of its own on phones.

use crate::layout::{Edge as _, word_chip_row};
use crate::theme::space;
use crate::zoom::px;
use caelum_core::{
    Conversation, ConversationDetails, ConversationKind, IdentityTrust, NotifyLevel, Protocol,
    ReportTarget, RoomSettings,
};
use gpui::{
    AnyElement, Context, Entity, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _,
};
use gpui_base::input::InputState;

use super::rooms::{Confirm, confirm_box};
use super::{CaelumApp, Detail, Panel, action_chip};
use crate::icons::{Icon, icon};
use crate::motion::HoverFadeExt as _;
use crate::theme::{Palette, Type as _};
use crate::widgets::{
    ButtonKind, avatar_or_image, button, button_inset, icon_button, radio_list, radio_row,
    selectable, text_field,
};

mod people;

/// Width of the panel beside the timeline.
pub(super) const INFO_WIDTH: f32 = 340.;
/// The conversation whose details show, and how.
#[derive(Clone, Copy)]
pub(super) struct Info<'a> {
    pub conversation: &'a Conversation,
    pub details: Option<&'a ConversationDetails>,
    pub protocol: Protocol,
    pub palette: &'a Palette,
}

impl<'a> Info<'a> {
    fn group(&self) -> bool {
        self.conversation.kind == ConversationKind::Group
    }

    fn room(&self) -> Option<&'a RoomSettings> {
        self.details.and_then(|d| d.room.as_ref())
    }

    fn section(&self, title: SharedString) -> gpui::Div {
        super::rooms::section(title, self.palette)
    }

    /// The other person in a direct chat: on XMPP, the chat's own address.
    fn other_person(&self) -> Option<String> {
        match self.protocol {
            Protocol::Matrix => self.conversation.peer.as_ref().map(|p| p.user_id.clone()),
            Protocol::Xmpp => (!self.group()).then(|| self.conversation.id.0.clone()),
        }
    }

    fn reportable(&self) -> bool {
        match self.protocol {
            Protocol::Matrix => self.group() || self.conversation.peer.is_some(),
            Protocol::Xmpp => !self.group() && self.conversation.invite.is_none(),
        }
    }

    /// What a report from here is about, where the server takes one.
    fn report_target(&self) -> Option<ReportTarget> {
        if self.group() {
            let id = self.conversation.id.clone();
            let can = self.protocol.capabilities();
            can.room_reports.then_some(ReportTarget::Room(id))
        } else {
            self.other_person().map(ReportTarget::User)
        }
    }
}

/// How safe a conversation is, in a sentence.
#[derive(Debug, PartialEq)]
struct Protection {
    title: &'static str,
    glyph: Icon,
    tone: ProtectionTone,
    text: String,
}

#[derive(Debug, PartialEq)]
enum ProtectionTone {
    Good,
    Neutral,
    Bad,
}

/// How messages in `conversation` are protected: by the other person's
/// identity where there is one, else by OMEMO being on or off, where it is
/// used.
fn protection(conversation: &Conversation, omemo: Option<bool>) -> Option<Protection> {
    let name = &conversation.name;
    let (title, glyph, tone, text) = match (conversation.peer.as_ref(), omemo) {
        (Some(peer), _) => {
            let (glyph, tone, text) = match peer.trust {
                IdentityTrust::Verified => (
                    Icon::ShieldCheck,
                    ProtectionTone::Good,
                    format!("You verified {name}."),
                ),
                IdentityTrust::Unverified => (
                    Icon::Shield,
                    ProtectionTone::Neutral,
                    format!("{name} is not verified yet."),
                ),
                IdentityTrust::Changed => (
                    Icon::ShieldAlert,
                    ProtectionTone::Bad,
                    format!("{name}'s identity changed since you verified them."),
                ),
            };
            ("Verification", glyph, tone, text)
        }
        (None, Some(true)) => (
            "Encryption",
            Icon::Lock,
            ProtectionTone::Good,
            "Messages are end-to-end encrypted with OMEMO.".to_owned(),
        ),
        (None, Some(false)) => (
            "Encryption",
            Icon::LockOpen,
            ProtectionTone::Bad,
            "Messages are not end-to-end encrypted.".to_owned(),
        ),
        (None, None) if conversation.encrypted => (
            "Encryption",
            Icon::Lock,
            ProtectionTone::Good,
            "Messages are end-to-end encrypted.".to_owned(),
        ),
        (None, None) => return None,
    };
    Some(Protection {
        title,
        glyph,
        tone,
        text,
    })
}

impl CaelumApp {
    /// The notification levels as a list to pick one from, each saying
    /// what it means, with a dot by the one chosen: a setting, not four
    /// buttons to press.
    pub(super) fn notify_choices(
        &self,
        conversation: &Conversation,
        protocol: Protocol,
        palette: &Palette,
        cx: &Context<Self>,
    ) -> gpui::Div {
        let group = conversation.kind == ConversationKind::Group;
        let default = match protocol {
            Protocol::Matrix => "Follows your account's notification settings",
            Protocol::Xmpp if group => {
                "Every message in private group chats, mentions in public ones"
            }
            Protocol::Xmpp => "Every new message",
        };
        let mentions = match protocol {
            Protocol::Matrix => "Messages that mention you or one of your keywords",
            Protocol::Xmpp => "Messages that mention your nickname",
        };
        let mut choices = radio_list();
        for (level, label, meaning) in [
            (NotifyLevel::Default, "Default", default),
            (NotifyLevel::All, "All messages", "Every new message"),
            (NotifyLevel::Mentions, "Mentions only", mentions),
            (NotifyLevel::Off, "Off", "Nothing here notifies you"),
        ] {
            let chosen = conversation.notify == level;
            let row = radio_row(
                gpui::ElementId::Name(format!("notify-{label}").into()),
                label,
                meaning,
                chosen,
                palette,
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.chat.update(cx, |chat, _| chat.set_notify(level));
                cx.notify();
            }));
            choices = choices.child(row);
        }
        choices
    }

    /// The details of a conversation.
    pub(super) fn render_info(
        &self,
        info: &Info,
        narrow: bool,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let palette = info.palette;
        let conversation = info.conversation;
        let room = info.room();
        let can = info.protocol.capabilities();
        let notifications = info
            .section("Notifications".into())
            .child(self.notify_choices(conversation, info.protocol, palette, cx));
        // Contacts are in the roster's groups; rooms are not in it.
        let grouped = can.groups_rooms || info.details.is_some_and(|d| d.can_remove);
        let organize = (grouped && !conversation.pending()).then(|| {
            let title = if can.organize { "Organize" } else { "Groups" };
            info.section(title.into()).child(self.render_organize(
                can.organize,
                conversation,
                palette,
                window,
                cx,
            ))
        });
        let pinned = room
            .and_then(|r| self.render_pinned(r, palette, cx))
            .map(|list| info.section("Pinned messages".into()).child(list));
        let room_settings = room
            .filter(|_| can.room_settings)
            .map(|r| {
                let own_id = self.own_id(cx);
                let own_server = own_id.split_once(':').map(|(_, s)| s).unwrap_or_default();
                self.render_room_settings(conversation, r, own_server, palette, window, cx)
            })
            .unwrap_or_default();

        // Above the on-screen keyboard, with the field being typed in kept
        // in view.
        let keyboard = self.hooks.keyboard_height();
        div()
            .flex()
            .flex_col()
            .h_full()
            .pb(px(keyboard))
            .when(narrow, |d| d.w_full())
            .when(!narrow, |d| {
                d.w(px(INFO_WIDTH))
                    .flex_none()
                    .border_l_1()
                    .border_color(palette.border)
            })
            .bg(palette.sidebar)
            .child(self.render_info_header(info, narrow, cx))
            .child(
                div()
                    .id("info-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.info_keep.handle)
                    .child(self.info_keep.start())
                    .child(self.render_info_identity(info, cx))
                    .child(self.render_quick_actions(info, cx))
                    .children(self.render_info_encryption(info, cx))
                    .children(self.render_common_rooms(info, cx))
                    .children(organize)
                    .child(notifications)
                    .children(pinned)
                    .children(info.group().then(|| self.render_people(info, window, cx)))
                    .children(self.render_details_settings(info, window, cx))
                    .children(room_settings)
                    .children(self.render_danger(info, cx))
                    .child(div().h(px(24.)))
                    .child(self.info_keep.apply(keyboard)),
            )
            .into_any_element()
    }

    fn render_info_header(&self, info: &Info, narrow: bool, cx: &Context<Self>) -> gpui::Div {
        let palette = info.palette;
        let group = info.group();
        div()
            .flex()
            .items_center()
            .gap_1()
            .h(px(space::HEADER))
            .pr(button_inset())
            .map(|d| {
                if narrow {
                    d.pl(button_inset())
                } else {
                    d.pl_4()
                }
            })
            .flex_none()
            .border_b_1()
            .border_color(palette.border)
            .when(narrow, |d| {
                d.child(icon_button(
                    "info-back",
                    Icon::ArrowLeft,
                    "Back to the conversation",
                    palette,
                    cx.listener(|this, _, window, cx| this.toggle_details(window, cx)),
                ))
            })
            .child(
                div()
                    .flex_1()
                    // On phones, where the chat's title was.
                    .map(|d| {
                        if narrow {
                            d.px_2().t_title()
                        } else {
                            d.t_name()
                        }
                    })
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette.foreground)
                    .child(if group { "Room info" } else { "Contact info" }),
            )
            .when(!narrow, |d| {
                d.child(icon_button(
                    "info-close",
                    Icon::X,
                    "Close",
                    palette,
                    cx.listener(|this, _, window, cx| this.toggle_details(window, cx)),
                ))
            })
    }

    /// Who or what this is.
    fn render_info_identity(&self, info: &Info, cx: &Context<Self>) -> gpui::Div {
        let conversation = info.conversation;
        let palette = info.palette;
        let muted = palette.muted_foreground;
        let chat = self.chat.read(cx);
        let account = chat.active();
        let image = account.and_then(|a| a.avatar_image(conversation.avatar.as_deref()));
        // A Matrix room's own ID ("!abc:server") means nothing to people;
        // a person's or an XMPP room's address does.
        let address = conversation
            .peer
            .as_ref()
            .map(|p| p.user_id.clone())
            .or_else(|| (!conversation.id.0.starts_with('!')).then(|| conversation.id.0.clone()));
        div()
            .flex()
            .flex_col()
            .items_center()
            .gap_2()
            .px_4()
            .pt_6()
            .pb_4()
            .child(avatar_or_image(
                image,
                &conversation.id.0,
                &conversation.name,
                80.,
                palette,
            ))
            .child(
                selectable("info-name", conversation.name.clone())
                    .t_title()
                    .text_center()
                    .text_color(palette.foreground),
            )
            .when_some(address, |d, address| {
                d.child(
                    selectable("info-address", address)
                        .t_meta()
                        .text_center()
                        .text_color(muted),
                )
            })
            .when_some(info.details.and_then(|d| d.topic.clone()), |d, topic| {
                d.child(
                    selectable("info-topic", topic)
                        .pt_1()
                        .t_small()
                        .text_center()
                        .text_color(palette.foreground),
                )
            })
    }

    /// What can be done from here at once.
    fn render_quick_actions(&self, info: &Info, cx: &Context<Self>) -> gpui::Div {
        let protocol = info.protocol;
        let palette = info.palette;
        div()
            .flex()
            .justify_center()
            .gap_2()
            .px_4()
            .pb_4()
            .child(quick_action(
                "info-search",
                Icon::Search,
                "Search",
                palette,
                cx.listener(|this, _, window, cx| {
                    this.open.show_details = false;
                    this.open_search(window, cx);
                }),
            ))
            .when(protocol.features().threads, |d| {
                d.child(quick_action(
                    "info-threads",
                    Icon::MessagesSquare,
                    "Threads",
                    palette,
                    cx.listener(|this, _, window, cx| {
                        this.open.show_details = false;
                        this.leave_timeline(window, cx);
                        this.open = Default::default();
                        this.chat
                            .update(cx, |chat, cx| chat.list_threads(false, cx));
                    }),
                ))
            })
    }

    /// How messages are protected, with the full panel a tap away.
    fn render_info_encryption(&self, info: &Info, cx: &Context<Self>) -> Option<gpui::Div> {
        let palette = info.palette;
        let omemo = self.chat.read(cx).open_security().map(|s| s.enabled);
        let manage = info.conversation.peer.is_some() || omemo.is_some();
        let Protection {
            title,
            glyph,
            tone,
            text,
        } = protection(info.conversation, omemo)?;
        let color = match tone {
            ProtectionTone::Good => palette.brand,
            ProtectionTone::Neutral => palette.muted_foreground,
            ProtectionTone::Bad => palette.destructive,
        };
        Some(
            info.section(title.into()).child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(icon(glyph, 18., color))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .t_small()
                            .text_color(palette.foreground)
                            .child(text),
                    )
                    .when(manage, |d| {
                        d.child(button(
                            "info-security",
                            "Manage",
                            ButtonKind::Outline,
                            palette,
                            cx.listener(|this, _, _, cx| {
                                this.open.show_details = false;
                                this.open.panel = Some(Panel::Security);
                                cx.notify();
                            }),
                        ))
                    }),
            ),
        )
    }

    /// The rooms shared with the person in a direct chat, where the
    /// server tells.
    fn render_common_rooms(&self, info: &Info, cx: &Context<Self>) -> Option<gpui::Div> {
        let conversation = info.conversation;
        let palette = info.palette;
        let muted = palette.muted_foreground;
        let can = info.protocol.capabilities();
        let chat = self.chat.read(cx);
        let account = chat.active();
        conversation
            .peer
            .as_ref()
            .filter(|_| can.mutual_rooms)
            .and_then(|peer| chat.mutual_rooms(&peer.user_id))
            .map(|rooms| {
                let mut list = div().flex().flex_col().gap_1();
                if rooms.is_empty() {
                    list = list.child(
                        div()
                            .t_small()
                            .text_color(muted)
                            .child("No other rooms in common."),
                    );
                }
                for (ix, room) in rooms.into_iter().enumerate() {
                    let id = room.id.clone();
                    list = list.child(
                        div().flex().fill_past_edges().child(
                            crate::widgets::Button::new(("info-common", ix))
                                .accessibility_label(format!("Open {}", room.name))
                                .flex()
                                .items_center()
                                .justify_start()
                                .gap_2()
                                .w_full()
                                .py_1()
                                .px_2()
                                .rounded(px(8.))
                                .cursor_pointer()
                                .hover_fade(gpui::transparent_black(), palette.accent)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.open.show_details = false;
                                    this.open_conversation(id.clone(), cx);
                                    cx.notify();
                                }))
                                .child(avatar_or_image(
                                    account.and_then(|a| a.avatar_image(room.avatar.as_deref())),
                                    &room.id.0,
                                    &room.name,
                                    32.,
                                    palette,
                                ))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .t_name()
                                        .text_color(palette.foreground)
                                        .child(room.name.clone()),
                                ),
                        ),
                    );
                }
                info.section("Rooms in common".into()).child(list)
            })
    }

    /// What the user may change.
    fn render_details_settings(
        &self,
        info: &Info,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<gpui::Div> {
        let conversation = info.conversation;
        let palette = info.palette;
        let muted = palette.muted_foreground;
        let group = info.group();
        let details = info.details?;
        // Anyone in an XMPP room goes by a nickname of their choosing.
        let nickname = details.nickname.as_ref().map(|_| {
            self.render_detail_field(
                info,
                "nickname",
                "Your nickname",
                &self.fields.nick,
                "Change",
                Detail::Nickname,
                window,
                cx,
            )
        });
        if !details.can_rename && !details.can_set_topic && !details.can_set_avatar {
            return group.then(|| {
                info.section("Settings".into())
                    .children(nickname)
                    .child(div().t_meta().text_color(muted).child(
                    "Only the room's owners and moderators can change its name, topic and picture.",
                ))
            });
        }
        let mut settings = info.section("Settings".into()).children(nickname);
        if details.can_rename {
            settings = settings.child(self.render_detail_field(
                info,
                "rename",
                if group {
                    "Name"
                } else {
                    "Name in your contacts"
                },
                &self.fields.rename,
                "Rename",
                Detail::Name,
                window,
                cx,
            ));
        }
        if details.can_set_topic {
            settings = settings.child(self.render_detail_field(
                info,
                "topic",
                "Topic",
                &self.fields.topic,
                "Set",
                Detail::Topic,
                window,
                cx,
            ));
        }
        if details.can_set_avatar && group {
            let has = conversation.avatar.is_some();
            settings = settings.child(
                word_chip_row()
                    .child(
                        action_chip(
                            "info-picture".into(),
                            if has {
                                "Change picture"
                            } else {
                                "Add a picture"
                            },
                            Some(icon(Icon::Image, 14., palette.foreground)),
                            palette,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.pick_room_picture(cx))),
                    )
                    .when(has, |d| {
                        d.child(
                            action_chip(
                                "info-picture-remove".into(),
                                "Remove picture",
                                Some(icon(Icon::X, 14., palette.foreground)),
                                palette,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.chat.update(cx, |chat, _| {
                                    chat.send_open(|conversation| {
                                        caelum_core::RoomCommand::SetRoomAvatar {
                                            conversation,
                                            path: None,
                                        }
                                    })
                                });
                            })),
                        )
                    }),
            );
        }
        if details.can_configure {
            settings = settings.child(
                word_chip_row().child(
                    action_chip(
                        "info-room-form".into(),
                        if details.room.is_some() {
                            "Permissions"
                        } else {
                            "More settings"
                        },
                        Some(icon(Icon::Settings, 14., palette.foreground)),
                        palette,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.chat.update(cx, |chat, cx| chat.open_room_form(cx));
                    })),
                ),
            );
        }
        Some(settings)
    }

    /// Leaving, or dropping the contact, which ask first; and telling the
    /// server's administrators about the room or the person, or not hearing
    /// from the person any more.
    fn render_danger(&self, info: &Info, cx: &Context<Self>) -> Option<gpui::Div> {
        let group = info.group();
        let can_leave = group || info.details.is_some_and(|d| d.can_remove);
        if !can_leave && !info.reportable() {
            return None;
        }
        let confirming = if group {
            self.open.confirm_leave
        } else {
            self.open.confirm_remove
        };
        let zone = div()
            .flex()
            .flex_col()
            .gap_3()
            .px_4()
            .py_4()
            .border_t_1()
            .border_color(info.palette.border);
        Some(if confirming {
            zone.child(self.render_leave_question(info, cx))
        } else {
            zone.children(self.render_report_actions(info, cx))
                .when(can_leave, |zone| zone.child(self.render_leave(info, cx)))
                .children(self.render_destroy(info, cx))
        })
    }

    /// Asks before leaving, or dropping the contact.
    fn render_leave_question(&self, info: &Info, cx: &Context<Self>) -> gpui::Div {
        let conversation = info.conversation;
        let palette = info.palette;
        let group = info.group();
        let can = info.protocol.capabilities();
        let question = if group {
            format!(
                "Leave {}? You will stop getting its messages.{}",
                conversation.name,
                if can.leaves_everywhere {
                    " Your other devices leave it too."
                } else {
                    ""
                }
            )
        } else {
            format!(
                "Remove {} from your contacts? You will stop seeing each other's status. \
                 The chat history stays.",
                conversation.name
            )
        };
        div()
            .flex()
            .flex_col()
            .gap_3()
            .p_3()
            .rounded(px(10.))
            .bg(palette.destructive.opacity(0.1))
            .child(
                div()
                    .t_small()
                    .text_color(palette.foreground)
                    .child(question),
            )
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        button(
                            "info-danger-cancel",
                            "Cancel",
                            ButtonKind::Outline,
                            palette,
                            cx.listener(|this, _, _, cx| {
                                this.open.confirm_leave = false;
                                this.open.confirm_remove = false;
                                cx.notify();
                            }),
                        )
                        .flex_1(),
                    )
                    .child(
                        button(
                            "info-danger-confirm",
                            if group { "Leave" } else { "Remove" },
                            ButtonKind::Danger,
                            palette,
                            cx.listener(move |this, _, _, cx| {
                                this.open.confirm_leave = false;
                                this.open.confirm_remove = false;
                                this.open.show_details = false;
                                this.chat.update(cx, |chat, _| {
                                    if group {
                                        chat.leave_conversation()
                                    } else {
                                        chat.remove_contact()
                                    }
                                });
                                cx.notify();
                            }),
                        )
                        .flex_1(),
                    ),
            )
    }

    fn render_report_actions(&self, info: &Info, cx: &Context<Self>) -> Option<gpui::Div> {
        let conversation = info.conversation;
        let palette = info.palette;
        let group = info.group();
        let can = info.protocol.capabilities();
        let peer = info.other_person();
        let target = info.report_target()?;
        let ignored = self
            .chat
            .read(cx)
            .active()
            .map(|a| a.ignored.clone())
            .unwrap_or_default();
        let name = conversation.name.clone();
        let mut chips = word_chip_row().child(
            action_chip(
                "info-report".into(),
                if group { "Report room" } else { "Report" },
                Some(icon(Icon::Flag, 14., palette.destructive)),
                palette,
            )
            .text_color(palette.destructive)
            .on_click(cx.listener(move |this, _, window, cx| {
                this.start_report(target.clone(), name.clone(), window, cx)
            })),
        );
        if let Some(peer) = peer.filter(|_| !group) {
            let is_ignored = ignored.contains(&peer);
            chips = chips.child(
                action_chip(
                    "info-ignore".into(),
                    super::rooms::ignore_label(can.blocks_on_server, is_ignored),
                    Some(icon(
                        if is_ignored { Icon::Eye } else { Icon::EyeOff },
                        14.,
                        palette.destructive,
                    )),
                    palette,
                )
                .text_color(palette.destructive)
                .on_click(cx.listener(move |this, _, _, cx| {
                    let user = peer.clone();
                    this.chat.update(cx, |chat, _| {
                        chat.send_active(caelum_core::AccountCommand::SetIgnored {
                            user,
                            ignored: !is_ignored,
                        })
                    });
                })),
            );
        }
        Some(chips)
    }

    fn render_leave(&self, info: &Info, cx: &Context<Self>) -> gpui::Div {
        let palette = info.palette;
        let group = info.group();
        word_chip_row().child(
            action_chip(
                "info-danger".into(),
                if group {
                    "Leave this room"
                } else {
                    "Remove contact"
                },
                Some(icon(
                    if group {
                        Icon::DoorOpen
                    } else {
                        Icon::UserMinus
                    },
                    14.,
                    palette.destructive,
                )),
                palette,
            )
            .text_color(palette.destructive)
            .on_click(cx.listener(move |this, _, _, cx| {
                if group {
                    this.open.confirm_leave = true;
                } else {
                    this.open.confirm_remove = true;
                }
                cx.notify();
            })),
        )
    }

    /// Closing the room for everyone, which asks first.
    fn render_destroy(&self, info: &Info, cx: &Context<Self>) -> Option<gpui::Div> {
        info.details.filter(|d| d.can_destroy)?;
        let palette = info.palette;
        if self.open.confirm == Some(Confirm::Destroy) {
            return Some(confirm_box(
                "Close this room for good? Everyone is sent away, and its messages are \
                 deleted from the server. This cannot be undone.",
                "Close room",
                true,
                palette,
                cx,
                |this, cx| {
                    this.open.confirm = None;
                    this.open.show_details = false;
                    this.chat.update(cx, |chat, _| {
                        chat.send_open(caelum_core::RoomCommand::DestroyRoom)
                    });
                },
            ));
        }
        let chip = action_chip(
            "info-destroy".into(),
            "Close room for everyone",
            Some(icon(Icon::Trash2, 14., palette.destructive)),
            palette,
        )
        .text_color(palette.destructive)
        .on_click(cx.listener(|this, _, _, cx| {
            this.open.confirm = Some(Confirm::Destroy);
            this.info_keep.handle.scroll_to_bottom();
            cx.notify();
        }));
        Some(word_chip_row().child(chip))
    }

    /// A field for one of the details, with the button that applies it.
    #[allow(clippy::too_many_arguments)]
    fn render_detail_field(
        &self,
        info: &Info,
        id: &'static str,
        label: &'static str,
        input: &Entity<InputState>,
        action: &'static str,
        detail: Detail,
        window: &Window,
        cx: &Context<Self>,
    ) -> gpui::Div {
        let palette = info.palette;
        div()
            .flex()
            .items_end()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(text_field(id, label, input, palette, window, cx)),
            )
            .child(
                button(
                    format!("{id}-submit"),
                    action,
                    ButtonKind::Secondary,
                    palette,
                    cx.listener(move |this, _, window, cx| this.submit_detail(detail, window, cx)),
                )
                .min_w(px(crate::widgets::FIELD_ACTION_WIDTH)),
            )
    }

    fn own_id(&self, cx: &gpui::App) -> String {
        let account = self.chat.read(cx).active();
        account.map(|a| a.user_id.clone()).unwrap_or_default()
    }
}

/// A round button with its name under it, for the panel's quick actions.
fn quick_action(
    id: &'static str,
    glyph: Icon,
    label: &'static str,
    palette: &Palette,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    crate::widgets::Button::new(id)
        .accessibility_label(label)
        .flex()
        .flex_col()
        .items_center()
        .gap_1()
        .w(px(84.))
        .py_2()
        .rounded(px(10.))
        .cursor_pointer()
        .hover_fade(palette.muted, palette.brand_wash)
        .on_click(on_click)
        .child(icon(glyph, 18., palette.foreground))
        .child(div().t_meta().text_color(palette.foreground).child(label))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protection_follows_identity_then_omemo_then_the_room() {
        let mut chat = Conversation::new("ana@example.org", "Ana", ConversationKind::Direct);
        assert_eq!(protection(&chat, None), None);
        let tone = |chat: &Conversation, omemo| protection(chat, omemo).unwrap().tone;
        assert_eq!(tone(&chat, Some(true)), ProtectionTone::Good);
        assert_eq!(tone(&chat, Some(false)), ProtectionTone::Bad);
        chat.encrypted = true;
        assert_eq!(tone(&chat, None), ProtectionTone::Good);
        chat.peer = Some(caelum_core::PeerIdentity {
            user_id: "@ana:example.org".into(),
            trust: IdentityTrust::Changed,
        });
        let changed = protection(&chat, Some(true)).unwrap();
        assert_eq!(changed.title, "Verification");
        assert_eq!(changed.tone, ProtectionTone::Bad);
    }

    #[gpui::test]
    fn rooms_are_reported_only_where_the_server_takes_it(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_base::init);
        let palette = cx.update(|cx| Palette::get(cx));
        let room = Conversation::new("room@muc.example.org", "Garden", ConversationKind::Group);
        let info = |protocol| Info {
            conversation: &room,
            details: None,
            protocol,
            palette: &palette,
        };
        assert!(info(Protocol::Matrix).report_target().is_some());
        assert!(info(Protocol::Xmpp).report_target().is_none());
    }
}
