// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! A room to look at before joining it.

use caelum_core::JoinRule;
use gpui::{
    AnyElement, Context, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _,
};

use super::CaelumApp;
use crate::icons::{Icon, icon};
use crate::theme::{Palette, Type as _};
use crate::widgets::{ButtonKind, avatar_or_image, button, selectable};
use crate::zoom::px;

/// Who may join a room, to someone who is not in it.
fn who_can_join(rule: JoinRule) -> &'static str {
    match rule {
        JoinRule::Public => "Anyone can join",
        JoinRule::Invite => "Only people invited can join",
        JoinRule::Knock => "Its members let people in who ask",
        JoinRule::Restricted => "Members of certain spaces, and people invited, can join",
        JoinRule::KnockRestricted => {
            "Members of certain spaces can join, and its members let others in who ask"
        }
        JoinRule::Other => "It has its own rule for who can join",
    }
}

impl CaelumApp {
    /// The dialog about the room the user may join.
    pub(super) fn render_room_preview(
        &self,
        palette: &Palette,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let chat = self.chat.read(cx);
        let account = chat.active()?;
        let previewed = chat.previewed.as_ref()?;
        let muted = palette.muted_foreground;
        let line = |text: String| div().t_small().text_color(muted).child(text);
        let fact = |glyph: Icon, text: String| {
            div()
                .flex()
                .items_center()
                .gap_3()
                .child(icon(glyph, 18., muted))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .t_small()
                        .text_color(palette.foreground)
                        .child(text),
                )
        };
        let body = match &previewed.result {
            None => div().child(line(format!("Looking up {}…", previewed.target))),
            Some(Err(error)) => div()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .t_title()
                        .text_color(palette.foreground)
                        .child(previewed.target.clone()),
                )
                .child(line(
                    "Your server says nothing about this room. You can still try to join it."
                        .to_owned(),
                ))
                .child(line(error.clone())),
            Some(Ok(preview)) => {
                let room = &preview.room;
                let members = match room.members {
                    1 => "1 member".to_owned(),
                    n => format!("{n} members"),
                };
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(avatar_or_image(
                                account.avatar_image(room.avatar.as_deref()),
                                &room.id.0,
                                &room.name,
                                48.,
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
                                            .t_title()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(palette.foreground)
                                            .child(room.name.clone()),
                                    )
                                    .children(room.alias.clone().map(|alias| {
                                        selectable("preview-alias", alias)
                                            .t_small()
                                            .text_color(muted)
                                    })),
                            ),
                    )
                    .children(room.topic.clone().map(|topic| {
                        div()
                            .id("preview-topic")
                            .max_h(px(160.))
                            .overflow_y_scroll()
                            .child(
                                selectable("preview-topic-text", topic)
                                    .t_small()
                                    .text_color(palette.foreground),
                            )
                    }))
                    .child(fact(
                        if room.space {
                            Icon::Layers
                        } else {
                            Icon::Users
                        },
                        match room.space {
                            true => format!("A space with {members}"),
                            false => members,
                        },
                    ))
                    .children(
                        preview
                            .join_rule
                            .map(|rule| fact(Icon::DoorOpen, who_can_join(rule).to_owned())),
                    )
                    .when(preview.world_readable, |d| {
                        d.child(fact(
                            Icon::Eye,
                            "Anyone can read its messages, members or not".to_owned(),
                        ))
                    })
            }
        };
        let found = previewed.result.as_ref().and_then(|r| r.as_ref().ok());
        // The user may have joined since, or be in it already.
        let joined = found
            .filter(|p| {
                p.room.joined
                    || account
                        .conversations
                        .get(&p.room.id)
                        .is_some_and(|c| c.invite.is_none())
            })
            .map(|p| p.room.id.clone());
        let action = match (&joined, found) {
            (Some(_), _) => "Open",
            (None, Some(p)) if p.join_rule == Some(JoinRule::Knock) => "Ask to join",
            _ => "Join",
        };
        let target = previewed.target.clone();
        let overlay = div()
            .id("preview-overlay")
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center();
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
                        .max_w(px(440.))
                        .p_5()
                        .rounded(px(12.))
                        .bg(palette.surface)
                        .border_1()
                        .border_color(palette.border)
                        .shadow_lg()
                        .child(body)
                        .child(
                            div()
                                .flex()
                                .justify_end()
                                .gap_2()
                                .child(button(
                                    "preview-cancel",
                                    "Cancel",
                                    ButtonKind::Ghost,
                                    palette,
                                    cx.listener(|this, _, _, cx| {
                                        this.chat.update(cx, |chat, cx| chat.close_preview(cx));
                                    }),
                                ))
                                .child(button(
                                    "preview-join",
                                    action,
                                    ButtonKind::Primary,
                                    palette,
                                    cx.listener(move |this, _, window, cx| {
                                        this.chat.update(cx, |chat, cx| chat.close_preview(cx));
                                        match joined.clone() {
                                            Some(id) => this.open_known(id, window, cx),
                                            None => {
                                                let target = target.clone();
                                                this.chat.update(cx, |chat, _| chat.join(target));
                                            }
                                        }
                                    }),
                                )),
                        ),
                )
                .into_any_element(),
        )
    }

    /// Opens a conversation the user is in, or a space's rooms.
    pub(super) fn open_known(
        &mut self,
        id: caelum_core::ConversationId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let space = self
            .chat
            .read(cx)
            .active()
            .is_some_and(|a| a.spaces.iter().any(|s| s.id == id));
        match space {
            true => self.open_space_page(id, window, cx),
            false => self.open_conversation(id, cx),
        }
    }
}
