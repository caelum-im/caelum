//! A conversation's details: who it is, who is in it, how it notifies,
//! how it is encrypted, what the user may change and how to leave it. A
//! panel beside the timeline on wide windows, a screen of its own on phones.

use conflux_core::{
    Conversation, ConversationDetails, ConversationKind, IdentityTrust, NotifyLevel, Protocol,
};
use gpui::{
    AnyElement, Context, Entity, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_base::input::InputState;

use super::{ConfluxApp, Detail, action_chip};
use crate::icons::{Icon, icon};
use crate::motion::HoverFadeExt as _;
use crate::theme::{Palette, Type as _};
use crate::widgets::{
    ButtonKind, avatar, avatar_or_image, button, icon_button, selectable, text_field,
};

/// Width of the panel beside the timeline.
pub(super) const INFO_WIDTH: f32 = 340.;
/// Members listed before "Show all".
const MEMBERS_SHOWN: usize = 30;

impl ConfluxApp {
    /// The notification levels to choose from, and what the chosen one
    /// means.
    pub(super) fn notify_choices(
        &self,
        conversation: &Conversation,
        protocol: Protocol,
        palette: &Palette,
        cx: &Context<Self>,
    ) -> gpui::Div {
        let group = conversation.kind == ConversationKind::Group;
        let explanation = match (conversation.notify, protocol) {
            (NotifyLevel::Default, Protocol::Matrix) => {
                "Follows your account's notification settings."
            }
            (NotifyLevel::Default, Protocol::Xmpp) if group => {
                "Every message in private group chats; in public ones, only messages that \
                 mention you."
            }
            (NotifyLevel::Default, Protocol::Xmpp) | (NotifyLevel::All, _) => {
                "Every new message notifies you."
            }
            (NotifyLevel::Mentions, Protocol::Matrix) => {
                "Only messages that mention you or one of your keywords notify you."
            }
            (NotifyLevel::Mentions, Protocol::Xmpp) => {
                "Only messages that mention your nickname notify you."
            }
            (NotifyLevel::Off, _) => "Nothing here notifies you.",
        };
        let mut choices = div().flex().flex_col().gap_1();
        for (level, label) in [
            (NotifyLevel::Default, "Default"),
            (NotifyLevel::All, "All messages"),
            (NotifyLevel::Mentions, "Mentions"),
            (NotifyLevel::Off, "Off"),
        ] {
            let chosen = conversation.notify == level;
            let mut chip = action_chip(
                format!("notify-{label}"),
                label,
                chosen.then(|| icon(Icon::Check, 16., palette.primary_foreground)),
                palette,
            )
            .selected(chosen)
            .justify_center()
            .rounded(px(8.))
            .h(px(40.));
            if chosen {
                chip = chip
                    .colors(palette.primary, palette.primary.opacity(0.88))
                    .text_color(palette.primary_foreground);
            }
            choices = choices.child(chip.on_click(cx.listener(move |this, _, _, cx| {
                this.chat.update(cx, |chat, _| chat.set_notify(level));
                cx.notify();
            })));
        }
        div().flex().flex_col().gap_2().child(choices).child(
            div()
                .t_meta()
                .text_color(palette.muted_foreground)
                .child(explanation),
        )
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
                        .font_weight(FontWeight::SEMIBOLD)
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

        // Who is in it.
        let people = group.then(|| {
            let title = match &members {
                Some(list) if list.len() == 1 => "1 member".to_owned(),
                Some(list) => format!("{} members", list.len()),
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
                    for member in all.iter().take(shown) {
                        // An XMPP occupant's address is just the room and nickname.
                        let detail = (!member.id.ends_with(&format!("/{}", member.name)))
                            .then(|| member.id.clone());
                        list = list.child(
                            div()
                                .flex()
                                .items_center()
                                .gap_3()
                                .py_1()
                                .child(avatar(&member.id, &member.name, 32., palette))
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
                                ),
                        );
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
            }
            people
        });

        // What the user may change.
        let settings = details.and_then(|details| {
            if !details.can_rename && !details.can_set_topic {
                return group.then(|| {
                    section("Settings".into()).child(
                        div()
                            .t_meta()
                            .text_color(muted)
                            .child("Only the room's owners and moderators can change it."),
                    )
                });
            }
            let mut settings = section("Settings".into());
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
            Some(settings)
        });

        // Leaving, or dropping the contact, asks first.
        let can_remove = details.is_some_and(|d| d.can_remove);
        let danger = (group || can_remove).then(|| {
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
                zone = zone.child(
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
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if group {
                                this.confirm_leave = true;
                            } else {
                                this.confirm_remove = true;
                            }
                            cx.notify();
                        })),
                    ),
                );
            }
            zone
        });

        div()
            .flex()
            .flex_col()
            .h_full()
            .when(narrow, |d| d.w_full())
            .when(!narrow, |d| {
                d.w(px(INFO_WIDTH))
                    .flex_none()
                    .border_l_1()
                    .border_color(palette.border)
            })
            .bg(palette.surface)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .h(px(56.))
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
                            .font_weight(FontWeight::SEMIBOLD)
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
                    .child(identity)
                    .child(quick)
                    .children(encryption)
                    .child(notifications)
                    .children(people)
                    .children(settings)
                    .children(danger)
                    .child(div().h(px(24.))),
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
    let hover = palette.accent;
    gpui_base::Button::new(id)
        .accessibility_label(label)
        .flex()
        .flex_col()
        .items_center()
        .gap_1()
        .w(px(84.))
        .py_2()
        .rounded(px(10.))
        .cursor_pointer()
        .hover_fade(palette.muted, hover)
        .on_click(on_click)
        .child(icon(glyph, 18., palette.foreground))
        .child(div().t_meta().text_color(palette.foreground).child(label))
}
