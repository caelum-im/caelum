//! A conversation's details: who it is, who is in it, how it notifies,
//! how it is encrypted, what the user may change and how to leave it. A
//! panel beside the timeline on wide windows, a screen of its own on phones.

use crate::zoom::px;
use anemo_core::{
    Conversation, ConversationDetails, ConversationKind, IdentityTrust, Membership, NotifyLevel,
    Protocol, ReportTarget,
};
use gpui::{
    AnyElement, Context, Entity, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _,
};
use gpui_base::input::InputState;

use super::{AnemoApp, Detail, action_chip};
use crate::icons::{Icon, icon};
use crate::motion::HoverFadeExt as _;
use crate::theme::{Palette, Type as _};
use crate::widgets::{ButtonKind, avatar_or_image, button, icon_button, selectable, text_field};

/// Width of the panel beside the timeline.
pub(super) const INFO_WIDTH: f32 = 340.;
/// Members listed before "Show all".
const MEMBERS_SHOWN: usize = 30;

impl AnemoApp {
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
        let mut choices = div().flex().flex_col();
        for (level, label, meaning) in [
            (NotifyLevel::Default, "Default", default),
            (NotifyLevel::All, "All messages", "Every new message"),
            (NotifyLevel::Mentions, "Mentions only", mentions),
            (NotifyLevel::Off, "Off", "Nothing here notifies you"),
        ] {
            let chosen = conversation.notify == level;
            let radio = div()
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(px(18.))
                .rounded_full()
                .border_2()
                .border_color(if chosen { palette.brand } else { palette.input })
                .when(chosen, |d| {
                    d.child(div().size(px(8.)).rounded_full().bg(palette.brand))
                });
            let row = crate::widgets::Button::new(gpui::ElementId::Name(
                format!("notify-{label}").into(),
            ))
            .accessibility_label(format!("{label}: {meaning}"))
            .role(gpui::Role::RadioButton)
            .selected(chosen)
            .flex()
            .items_center()
            .justify_start()
            .gap_3()
            .w_full()
            .px_2()
            .py(px(6.))
            .rounded(px(8.))
            .cursor_pointer()
            .hover_fade(gpui::transparent_black(), palette.accent)
            .child(radio)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .t_small()
                            .text_color(palette.foreground)
                            .when(chosen, |d| d.font_weight(FontWeight::MEDIUM))
                            .child(label),
                    )
                    .child(
                        div()
                            .t_meta()
                            .text_color(palette.muted_foreground)
                            .child(meaning),
                    ),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.chat.update(cx, |chat, _| chat.set_notify(level));
                cx.notify();
            }));
            choices = choices.child(row);
        }
        choices
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_info(
        &self,
        conversation: &Conversation,
        details: Option<&ConversationDetails>,
        protocol: Protocol,
        narrow: bool,
        palette: &Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let group = conversation.kind == ConversationKind::Group;
        let chat = self.chat.read(cx);
        let account = chat.active();
        let image = account.and_then(|a| a.avatar_image(conversation.avatar.as_deref()));
        let members = chat.open_members().map(<[_]>::to_vec);
        let security = chat.open_security().cloned();
        // A Matrix room's own ID ("!abc:server") means nothing to people;
        // a person's or an XMPP room's address does.
        let address = conversation
            .peer
            .as_ref()
            .map(|p| p.user_id.clone())
            .or_else(|| (!conversation.id.0.starts_with('!')).then(|| conversation.id.0.clone()));
        let topic = details.and_then(|d| d.topic.clone());
        let muted = palette.muted_foreground;
        let room = details.and_then(|d| d.room.as_ref());
        let matrix = protocol == Protocol::Matrix;
        let own_id = account.map(|a| a.user_id.clone()).unwrap_or_default();
        let ignored = account.map(|a| a.ignored.clone()).unwrap_or_default();

        let section = |title: SharedString| {
            div()
                .flex()
                .flex_col()
                .gap_3()
                .px_4()
                .py_4()
                .border_t_1()
                .border_color(palette.border)
                .child(
                    div()
                        .t_small()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.foreground)
                        .child(title),
                )
        };
        let row = |id: &'static str,
                   label: &'static str,
                   input: &Entity<InputState>,
                   action: &'static str,
                   detail: Detail| {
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
                .child(button(
                    format!("{id}-submit"),
                    action,
                    ButtonKind::Secondary,
                    palette,
                    cx.listener(move |this, _, window, cx| this.submit_detail(detail, window, cx)),
                ))
        };

        // Who or what this is.
        let identity = div()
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
            .when_some(topic.clone(), |d, topic| {
                d.child(
                    selectable("info-topic", topic)
                        .pt_1()
                        .t_small()
                        .text_center()
                        .text_color(palette.foreground),
                )
            });

        // What can be done from here at once.
        let quick = div()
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
                    this.show_details = false;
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
                        this.show_details = false;
                        this.leave_timeline(window, cx);
                        this.clear_conversation_ui();
                        this.chat
                            .update(cx, |chat, cx| chat.list_threads(false, cx));
                    }),
                ))
            });

        let notifications = section("Notifications".into()).child(self.notify_choices(
            conversation,
            protocol,
            palette,
            cx,
        ));

        // How messages are protected, with the full panel a tap away.
        let encryption = if let Some(peer) = &conversation.peer {
            let (glyph, color, text) = match peer.trust {
                IdentityTrust::Verified => (
                    Icon::ShieldCheck,
                    palette.brand,
                    format!("You verified {}.", conversation.name),
                ),
                IdentityTrust::Unverified => (
                    Icon::Shield,
                    muted,
                    format!("{} is not verified yet.", conversation.name),
                ),
                IdentityTrust::Changed => (
                    Icon::ShieldAlert,
                    palette.destructive,
                    format!(
                        "{}'s identity changed since you verified them.",
                        conversation.name
                    ),
                ),
            };
            Some((glyph, color, text, "Verification"))
        } else if let Some(security) = &security {
            let (glyph, color, text) = if security.enabled {
                (
                    Icon::Lock,
                    palette.brand,
                    "Messages are end-to-end encrypted with OMEMO.".to_owned(),
                )
            } else {
                (
                    Icon::LockOpen,
                    palette.destructive,
                    "Messages are not end-to-end encrypted.".to_owned(),
                )
            };
            Some((glyph, color, text, "Encryption"))
        } else if conversation.encrypted {
            Some((
                Icon::Lock,
                palette.brand,
                "Messages are end-to-end encrypted.".to_owned(),
                "Encryption",
            ))
        } else {
            None
        };
        let manage = conversation.peer.is_some() || security.is_some();
        let encryption = encryption.map(|(glyph, color, text, title)| {
            section(title.into()).child(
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
                                this.show_details = false;
                                this.show_security = true;
                                this.show_notify = false;
                                cx.notify();
                            }),
                        ))
                    }),
            )
        });

        // The rooms shared with the person in a direct chat, where the
        // server tells.
        let common = conversation
            .peer
            .as_ref()
            .filter(|_| matrix)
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
                        crate::widgets::Button::new(("info-common", ix))
                            .accessibility_label(format!("Open {}", room.name))
                            .flex()
                            .items_center()
                            .justify_start()
                            .gap_3()
                            .w_full()
                            .py_1()
                            .px_1()
                            .rounded(px(8.))
                            .cursor_pointer()
                            .hover_fade(gpui::transparent_black(), palette.accent)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.show_details = false;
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
                                    .t_small()
                                    .text_color(palette.foreground)
                                    .child(room.name.clone()),
                            ),
                    );
                }
                section("Rooms in common".into()).child(list)
            });

        // Who is in it.
        let people = group.then(|| {
            // Those asking to join are not members yet.
            let count = members.as_ref().map(|list| {
                list.iter()
                    .filter(|m| m.membership != Membership::Knocking)
                    .count()
            });
            let title = match count {
                Some(1) => "1 member".to_owned(),
                Some(n) => format!("{n} members"),
                None => "Members".to_owned(),
            };
            let mut list = div().flex().flex_col().gap_1();
            match &members {
                None => {
                    list = list.child(div().t_small().text_color(muted).child("Loading…"));
                }
                Some(all) => {
                    let shown = if self.all_members {
                        all.len()
                    } else {
                        MEMBERS_SHOWN
                    };
                    // Requests to join come first, then the members, then
                    // those banned, each under its own heading but the
                    // members when nothing comes before them.
                    let mut heading = None;
                    for (ix, member) in all.iter().take(shown).enumerate() {
                        let group = match member.membership {
                            Membership::Knocking => "Requests to join",
                            Membership::Banned => "Banned",
                            _ => "Members",
                        };
                        if heading != Some(group) {
                            if heading.is_some() || group != "Members" {
                                list = list.child(
                                    div()
                                        .when(heading.is_some(), |d| d.pt_2())
                                        .t_meta()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(muted)
                                        .child(group),
                                );
                            }
                            heading = Some(group);
                        }
                        // An XMPP occupant's address is just the room and nickname.
                        let address = (!member.id.ends_with(&format!("/{}", member.name)))
                            .then(|| member.id.clone());
                        let state = match member.membership {
                            Membership::Invited => Some("Invited"),
                            Membership::Knocking => Some("Asks to join"),
                            _ => None,
                        };
                        let detail = [address.as_deref(), state]
                            .into_iter()
                            .flatten()
                            .collect::<Vec<_>>()
                            .join(" · ");
                        let detail = (!detail.is_empty()).then_some(detail);
                        let role = member.role();
                        let open = self.rooms.member.as_ref() == Some(&member.id);
                        let id = member.id.clone();
                        list = list.child(
                            div()
                                .id(("info-member", ix))
                                .flex()
                                .items_center()
                                .gap_3()
                                .py_1()
                                .px_1()
                                .rounded(px(8.))
                                // XMPP rooms have actions once joined.
                                .when(matrix || room.is_some(), |d| {
                                    d.cursor_pointer().hover(|s| s.bg(palette.accent)).on_click(
                                        cx.listener(move |this, _, _, cx| {
                                            this.rooms.member =
                                                if this.rooms.member.as_ref() == Some(&id) {
                                                    None
                                                } else {
                                                    Some(id.clone())
                                                };
                                            this.rooms.confirm = None;
                                            cx.notify();
                                        }),
                                    )
                                })
                                .child(avatar_or_image(
                                    account.and_then(|a| a.avatar_image(member.avatar.as_deref())),
                                    &member.id,
                                    &member.name,
                                    32.,
                                    palette,
                                ))
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .flex_1()
                                        .min_w_0()
                                        .child(
                                            div()
                                                .truncate()
                                                .t_small()
                                                .text_color(palette.foreground)
                                                .child(member.name.clone()),
                                        )
                                        .children(detail.map(|detail| {
                                            div()
                                                .truncate()
                                                .t_meta()
                                                .text_color(muted)
                                                .child(detail)
                                        })),
                                )
                                .children(role.map(|role| {
                                    div()
                                        .flex_none()
                                        .px_2()
                                        .rounded_full()
                                        .bg(palette.muted)
                                        .t_meta()
                                        .text_color(palette.muted_foreground)
                                        .child(role)
                                })),
                        );
                        if open {
                            list = list.child(div().pl(px(44.)).pb_2().child(
                                self.render_member_actions(
                                    member,
                                    &own_id,
                                    room,
                                    ignored.contains(&member.id),
                                    palette,
                                    window,
                                    cx,
                                ),
                            ));
                        }
                    }
                    if all.len() > MEMBERS_SHOWN && !self.all_members {
                        list = list.child(
                            div().pt_1().child(
                                action_chip(
                                    "info-all-members".into(),
                                    "Show everyone",
                                    Some(icon(Icon::ChevronDown, 14., palette.foreground)),
                                    palette,
                                )
                                .on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.all_members = true;
                                        cx.notify();
                                    },
                                )),
                            ),
                        );
                    }
                }
            }
            let mut people = section(title.into()).child(list);
            if details.is_some_and(|d| d.can_invite) {
                let label = match protocol {
                    Protocol::Matrix => "Invite by user ID",
                    Protocol::Xmpp => "Invite by address",
                };
                people = people.child(row(
                    "invite",
                    label,
                    &self.invite_input,
                    "Invite",
                    Detail::Invite,
                ));
                if matrix {
                    people = people.children(self.render_user_matches(
                        &self.invite_input,
                        "invite-match",
                        palette,
                        cx,
                        |this, member, window, cx| {
                            let input = this.invite_input.clone();
                            super::rooms::complete_address(&input, &member.id, window, cx);
                        },
                    ));
                }
            }
            people
        });

        // What the user may change.
        let settings = details.and_then(|details| {
            // Anyone in an XMPP room goes by a nickname of their choosing.
            let nickname = details.nickname.as_ref().map(|_| {
                row(
                    "nickname",
                    "Your nickname",
                    &self.nick_input,
                    "Change",
                    Detail::Nickname,
                )
            });
            if !details.can_rename && !details.can_set_topic && !details.can_set_avatar {
                return group.then(|| {
                    section("Settings".into()).children(nickname).child(
                        div()
                            .t_meta()
                            .text_color(muted)
                            .child("Only the room's owners and moderators can change its name, topic and picture."),
                    )
                });
            }
            let mut settings = section("Settings".into()).children(nickname);
            if details.can_rename {
                settings = settings.child(row(
                    "rename",
                    if group {
                        "Name"
                    } else {
                        "Name in your contacts"
                    },
                    &self.rename_input,
                    "Rename",
                    Detail::Name,
                ));
            }
            if details.can_set_topic {
                settings = settings.child(row(
                    "topic",
                    "Topic",
                    &self.topic_input,
                    "Set",
                    Detail::Topic,
                ));
            }
            if details.can_set_avatar && group {
                let has = conversation.avatar.is_some();
                settings = settings.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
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
                                .on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.chat.update(cx, |chat, _| {
                                            chat.send_open(|conversation| {
                                                anemo_core::BackendCommand::SetRoomAvatar {
                                                    conversation,
                                                    path: None,
                                                }
                                            })
                                        });
                                    },
                                )),
                            )
                        }),
                );
            }
            Some(settings)
        });

        // How the user files it, on Matrix.
        let organize = (matrix && !conversation.pending()).then(|| {
            section("Organize".into()).child(self.render_organize(
                conversation,
                palette,
                window,
                cx,
            ))
        });
        let pinned = room
            .and_then(|r| self.render_pinned(r, palette, cx))
            .map(|list| section("Pinned messages".into()).child(list));
        let own_server = own_id.split_once(':').map(|(_, s)| s).unwrap_or_default();
        // XMPP rooms have none of these settings.
        let room_settings = room
            .filter(|_| matrix)
            .map(|r| self.render_room_settings(conversation, r, own_server, palette, window, cx))
            .unwrap_or_default();

        // Leaving, or dropping the contact, asks first.
        let can_remove = details.is_some_and(|d| d.can_remove);
        let reportable = match protocol {
            Protocol::Matrix => group || conversation.peer.is_some(),
            Protocol::Xmpp => !group && conversation.invite.is_none(),
        };
        let danger = (group || can_remove || reportable).then(|| {
            let confirming = if group {
                self.confirm_leave
            } else {
                self.confirm_remove
            };
            let mut zone = div()
                .flex()
                .flex_col()
                .gap_3()
                .px_4()
                .py_4()
                .border_t_1()
                .border_color(palette.border);
            if confirming {
                let question = if group {
                    format!(
                        "Leave {}? You will stop getting its messages.",
                        conversation.name
                    )
                } else {
                    format!(
                        "Remove {} from your contacts? You will stop seeing each other's status. \
                         The chat history stays.",
                        conversation.name
                    )
                };
                zone = zone.child(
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
                                            this.confirm_leave = false;
                                            this.confirm_remove = false;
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
                                            this.confirm_leave = false;
                                            this.confirm_remove = false;
                                            this.show_details = false;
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
                        ),
                );
            } else {
                // Telling the server's administrators about the room or the
                // person, and not hearing from the person any more.
                // The other person: on XMPP, the chat's own address.
                let peer = match protocol {
                    Protocol::Matrix => conversation.peer.as_ref().map(|p| p.user_id.clone()),
                    Protocol::Xmpp => (!group).then(|| conversation.id.0.clone()),
                };
                let target = match (group, &peer) {
                    (true, _) => Some(ReportTarget::Room(conversation.id.clone())),
                    (false, Some(peer)) => Some(ReportTarget::User(peer.clone())),
                    (false, None) => None,
                };
                // XMPP servers take reports about people only.
                if let Some(target) = target.filter(|_| matrix || !group) {
                    let name = conversation.name.clone();
                    let mut chips = div().flex().flex_wrap().gap_2().child(
                        action_chip(
                            "info-report".into(),
                            if group { "Report room" } else { "Report" },
                            Some(icon(Icon::Flag, 14., palette.destructive)),
                            palette,
                        )
                        .text_color(palette.destructive)
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.start_report(target.clone(), name.clone(), window, cx)
                            },
                        )),
                    );
                    if let Some(peer) = peer.filter(|_| !group) {
                        let is_ignored = ignored.contains(&peer);
                        chips = chips.child(
                            action_chip(
                                "info-ignore".into(),
                                super::rooms::ignore_label(!matrix, is_ignored),
                                Some(icon(
                                    if is_ignored { Icon::Eye } else { Icon::EyeOff },
                                    14.,
                                    palette.destructive,
                                )),
                                palette,
                            )
                            .text_color(palette.destructive)
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    let user = peer.clone();
                                    this.chat.update(cx, |chat, _| {
                                        chat.send_active(anemo_core::BackendCommand::SetIgnored {
                                            user,
                                            ignored: !is_ignored,
                                        })
                                    });
                                },
                            )),
                        );
                    }
                    zone = zone.child(chips);
                }
                zone = zone.when(group || can_remove, |zone| {
                    zone.child(
                        div().flex().child(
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
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    if group {
                                        this.confirm_leave = true;
                                    } else {
                                        this.confirm_remove = true;
                                    }
                                    cx.notify();
                                },
                            )),
                        ),
                    )
                });
            }
            zone
        });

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
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .h(px(super::sidebar::HEADER_HEIGHT))
                    .px_3()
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
                            .t_name()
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
                    }),
            )
            .child(
                div()
                    .id("info-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.info_keep.handle)
                    .child(self.info_keep.start())
                    .child(identity)
                    .child(quick)
                    .children(encryption)
                    .children(common)
                    .children(organize)
                    .child(notifications)
                    .children(pinned)
                    .children(people)
                    .children(settings)
                    .children(room_settings)
                    .children(danger)
                    .child(div().h(px(24.)))
                    .child(self.info_keep.apply(keyboard)),
            )
            .into_any_element()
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
