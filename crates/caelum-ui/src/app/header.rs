// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! The header over a conversation: who or what it is with, and its buttons.

use caelum_core::{
    ContactStatus, Conversation, ConversationDetails, ConversationKind, Features, IdentityTrust,
};
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, Context, IntoElement, ParentElement as _, Styled as _, Window, div, relative,
};

use super::open::{Panel, SideTab};
use super::{CaelumApp, MEMBERS_LAYOUT, MenuKind};
use crate::icons::{Icon, icon};
use crate::motion::HoverFadeExt as _;
use crate::theme::space;
use crate::theme::{Palette, Type as _};
use crate::widgets::{
    Button, avatar_or_image, button_inset, icon_button_in, selectable, with_status_dot,
};
use crate::zoom;
use crate::zoom::px;

impl CaelumApp {
    pub(super) fn render_header(
        &self,
        conversation: &Conversation,
        details: Option<&ConversationDetails>,
        palette: &Palette,
        narrow: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let chat = self.chat.read(cx);
        let features = chat
            .active()
            .map_or(Features::NONE, |a| a.protocol.features());
        let in_thread = chat.thread.is_some();
        let pending = conversation.pending();
        let clickable = !pending && !in_thread;
        let (title, subtitle) = if in_thread {
            ("Thread".to_owned(), conversation.name.clone())
        } else {
            let topic = details.and_then(|d| d.topic.as_deref());
            let members = chat.open_members().map(<[_]>::len);
            (
                conversation.name.clone(),
                subtitle(conversation, topic, members),
            )
        };
        let changed = conversation
            .peer
            .as_ref()
            .is_some_and(|p| p.trust == IdentityTrust::Changed);
        let members_toggle =
            conversation.kind == ConversationKind::Group && !in_thread && !pending && !narrow;
        let menu_anchor = crate::widgets::Anchor::default();
        div()
            .flex()
            .items_center()
            .gap_1()
            .h(px(space::HEADER))
            .pl(if narrow || in_thread {
                button_inset()
            } else {
                px(8.)
            })
            .pr(button_inset())
            .flex_none()
            .border_b_1()
            .border_color(palette.border)
            .when(narrow || in_thread, |d| {
                d.child(icon_button_in(
                    "back",
                    Icon::ArrowLeft,
                    18.,
                    palette.muted_foreground,
                    if in_thread {
                        "Back to the conversation"
                    } else {
                        "Back"
                    },
                    palette,
                    cx.listener(|this, _, window, cx| this.back(window, cx)),
                ))
            })
            .child(
                Button::new("chat-title")
                    .hover_fade(
                        gpui::transparent_black(),
                        if clickable {
                            palette.fill_hover
                        } else {
                            gpui::transparent_black()
                        },
                    )
                    .accessibility_label(format!("{}: details", conversation.name))
                    .flex()
                    .items_center()
                    .justify_start()
                    .gap_2()
                    .min_w_0()
                    .flex_shrink_0()
                    .when(!narrow, |d| d.max_w(relative(0.5)))
                    .tap_height(36.)
                    .px_2()
                    .rounded(px(6.))
                    .when(narrow, |d| d.flex_1())
                    .when(clickable, |d| {
                        d.cursor_pointer().on_click(
                            cx.listener(|this, _, window, cx| this.toggle_details(window, cx)),
                        )
                    })
                    .child(self.render_header_mark(conversation, in_thread, palette, cx))
                    .child(title_lines(
                        title,
                        narrow.then(|| subtitle.clone()),
                        palette,
                    )),
            )
            .when(!narrow, |d| {
                d.child(beside_title(subtitle.clone(), palette))
            })
            .when(changed, |d| {
                d.child(icon_button_in(
                    "identity",
                    Icon::ShieldAlert,
                    18.,
                    palette.destructive,
                    "Identity changed",
                    palette,
                    cx.listener(|this, _, _, cx| {
                        this.open.toggle_panel(Panel::Security);
                        cx.notify();
                    }),
                ))
            })
            .when(!in_thread && self.offers_calls(cx), |d| {
                let mark = crate::widgets::Anchor::default();
                let anchor = mark.clone();
                d.child(
                    icon_button_in(
                        "call",
                        Icon::Phone,
                        18.,
                        palette.muted_foreground,
                        "Call",
                        palette,
                        cx.listener(move |this, _, _, cx| {
                            this.toggle_menu(MenuKind::Call, anchor.bounds(), cx)
                        }),
                    )
                    .child(mark.mark()),
                )
            })
            .when(!narrow && features.threads && !in_thread && !pending, |d| {
                d.child(icon_button_in(
                    "threads",
                    Icon::MessagesSquare,
                    18.,
                    if chat.has_unread_threads() {
                        palette.brand
                    } else {
                        palette.muted_foreground
                    },
                    "Threads",
                    palette,
                    cx.listener(|this, _, window, cx| {
                        this.leave_timeline(window, cx);
                        this.open = Default::default();
                        this.chat
                            .update(cx, |chat, cx| chat.list_threads(false, cx));
                    }),
                ))
            })
            .when(members_toggle, |d| {
                d.child(self.render_members_toggle(palette, window, cx))
            })
            .when(!in_thread && !pending, |d| {
                d.child(icon_button_in(
                    "search",
                    Icon::Search,
                    18.,
                    palette.muted_foreground,
                    "Search this conversation",
                    palette,
                    cx.listener(|this, _, window, cx| this.open_search(window, cx)),
                ))
            })
            .when_some(
                chat.thread.as_ref().and_then(|t| t.followed),
                |d, followed| {
                    d.child(icon_button_in(
                        "follow-thread",
                        if followed { Icon::Bell } else { Icon::BellOff },
                        18.,
                        if followed {
                            palette.foreground
                        } else {
                            palette.muted_foreground
                        },
                        if followed {
                            "Stop notifications for this thread"
                        } else {
                            "Notify me of replies in this thread"
                        },
                        palette,
                        cx.listener(move |this, _, _, cx| {
                            this.chat.read(cx).follow_thread(!followed);
                        }),
                    ))
                },
            )
            .when(!pending && !in_thread, |d| {
                let anchor = menu_anchor.clone();
                d.child(
                    icon_button_in(
                        "room-menu",
                        Icon::EllipsisVertical,
                        18.,
                        palette.muted_foreground,
                        "More",
                        palette,
                        cx.listener(move |this, _, _, cx| {
                            this.toggle_menu(MenuKind::Room, anchor.bounds(), cx)
                        }),
                    )
                    .child(menu_anchor.mark()),
                )
            })
    }

    /// The person's picture, or what kind of room it is.
    fn render_header_mark(
        &self,
        conversation: &Conversation,
        in_thread: bool,
        palette: &Palette,
        cx: &gpui::App,
    ) -> AnyElement {
        if conversation.kind == ConversationKind::Group || in_thread {
            icon(
                if in_thread {
                    Icon::MessagesSquare
                } else if conversation.encrypted {
                    Icon::LockKeyhole
                } else {
                    Icon::Hash
                },
                20.,
                palette.faint,
            )
            .into_any_element()
        } else {
            with_status_dot(
                avatar_or_image(
                    self.chat
                        .read(cx)
                        .active()
                        .and_then(|a| a.avatar_image(conversation.avatar.as_deref())),
                    &conversation.id.0,
                    &conversation.name,
                    24.,
                    palette,
                ),
                24.,
                conversation.presence.map(|p| palette.presence(p)),
                palette.background,
            )
            .into_any_element()
        }
    }

    fn render_members_toggle(
        &self,
        palette: &Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let width = zoom::viewport_width(window);
        let on = self.side_shown(width, cx) == Some(SideTab::Members);
        icon_button_in(
            "members",
            Icon::Users,
            18.,
            if on {
                palette.foreground
            } else {
                palette.muted_foreground
            },
            if on {
                "Hide the member list"
            } else {
                "Show the member list"
            },
            palette,
            cx.listener(move |this, _, window, cx| {
                if on {
                    this.close_side(window, cx);
                } else if width >= MEMBERS_LAYOUT {
                    // It stays from one conversation to the next.
                    this.show_members = true;
                    this.open.show_details = false;
                    this.load_members(cx);
                    cx.notify();
                } else {
                    this.open_side(SideTab::Members, window, cx);
                }
            }),
        )
        .colors(
            if on {
                palette.fill_selected
            } else {
                gpui::transparent_black()
            },
            if on {
                palette.fill_selected
            } else {
                palette.fill_hover
            },
        )
    }
}

/// What stands beside a conversation's name. A room's own ID means nothing
/// to people: the topic, else how many are in it. A person's address does,
/// so it stays, after whether they are there.
fn subtitle(conversation: &Conversation, topic: Option<&str>, members: Option<usize>) -> String {
    if conversation.kind == ConversationKind::Group {
        return match (topic, members) {
            (Some(topic), _) => topic.to_owned(),
            (None, Some(1)) => "1 member".to_owned(),
            (None, Some(n)) => format!("{n} members"),
            (None, None) => String::new(),
        };
    }
    let state = match (conversation.presence, conversation.contact) {
        // What the person says they are up to says more than where.
        (Some(presence), _) => Some(match &conversation.status {
            Some(status) => format!("{} · {status}", presence.label()),
            None => presence.label().to_owned(),
        }),
        (None, Some(ContactStatus::Requested)) => Some("Contact request sent".to_owned()),
        _ => None,
    };
    // Someone without a name shows by address already: the line under it
    // does not repeat it.
    let address = address(conversation);
    let address = (address != conversation.name).then(|| address.to_owned());
    let parts: Vec<String> = state.into_iter().chain(address).collect();
    parts.join(" · ")
}

/// The address of the person a direct chat is with. A Matrix one shows the
/// person's ID rather than the room's, which before joining only the
/// invitation knows.
fn address(conversation: &Conversation) -> &str {
    let invited_by = conversation
        .invite
        .as_ref()
        .filter(|_| conversation.kind == ConversationKind::Direct)
        .and_then(|i| i.inviter_address.as_deref());
    conversation
        .peer
        .as_ref()
        .map(|p| p.user_id.as_str())
        .or(invited_by)
        .unwrap_or(conversation.id.0.as_str())
}

/// A pane's title, with `under` on a line below it where there is no room
/// beside it.
pub(super) fn title_lines(title: String, under: Option<String>, palette: &Palette) -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .min_w_0()
        .child(
            div()
                .truncate()
                .t_title()
                .text_color(palette.foreground)
                .child(title),
        )
        .children(under.filter(|under| !under.is_empty()).map(|under| {
            div()
                .truncate()
                .t_meta()
                .text_color(palette.muted_foreground)
                .child(under)
        }))
}

/// What a wide pane's header says beside its title, after a rule.
pub(super) fn beside_title(text: String, palette: &Palette) -> gpui::Div {
    div()
        .flex()
        .items_center()
        .gap_3()
        .flex_1()
        .min_w_0()
        .when(!text.is_empty(), |d| {
            d.child(div().flex_none().w(px(1.)).h(px(20.)).bg(palette.border))
                .child(
                    selectable("chat-subtitle", text)
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .t_small()
                        .text_color(palette.muted_foreground),
                )
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use caelum_core::Presence;

    fn conversation(kind: ConversationKind, id: &str, name: &str) -> Conversation {
        Conversation::new(id, name, kind)
    }

    #[test]
    fn a_room_shows_its_topic_or_how_many_are_in_it() {
        let room = conversation(ConversationKind::Group, "!abc:example.org", "Garden");
        assert_eq!(subtitle(&room, Some("Plants"), Some(4)), "Plants");
        assert_eq!(subtitle(&room, None, Some(4)), "4 members");
        assert_eq!(subtitle(&room, None, Some(1)), "1 member");
        assert_eq!(subtitle(&room, None, None), "");
    }

    #[test]
    fn a_person_shows_what_they_say_and_their_address_once() {
        let mut ana = conversation(ConversationKind::Direct, "ana@example.org", "Ana");
        assert_eq!(subtitle(&ana, None, None), "ana@example.org");
        ana.contact = Some(ContactStatus::Requested);
        assert_eq!(
            subtitle(&ana, None, None),
            "Contact request sent · ana@example.org"
        );
        ana.presence = Some(Presence::Online);
        ana.status = Some("Gardening".into());
        ana.name = "ana@example.org".into();
        assert_eq!(subtitle(&ana, None, None), "Online · Gardening");
    }
}
