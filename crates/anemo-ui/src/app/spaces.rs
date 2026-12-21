//! The rooms of a Matrix space, joined or not, to open or join.

use gpui::{
    AnyElement, Context, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, div, prelude::FluentBuilder as _,
};

use super::AnemoApp;
use crate::icons::{Icon, icon};
use crate::motion::HoverFadeExt as _;
use crate::state::{Account, SpaceRooms};
use crate::theme::{Palette, Type as _};
use crate::widgets::{ButtonKind, avatar_or_image, button, button_inset, icon_button, target_size};
use crate::zoom::px;

impl AnemoApp {
    /// The rooms of a space, joined or not, in place of the conversation
    /// list.
    pub(super) fn render_space_rooms(
        &self,
        account: &Account,
        listing: &SpaceRooms,
        palette: &Palette,
        cx: &Context<Self>,
    ) -> AnyElement {
        let name = account
            .spaces
            .iter()
            .find(|s| s.id == listing.space)
            .map_or_else(|| listing.space.0.clone(), |s| s.name.clone());
        let hover = palette.accent;
        let rows = listing
            .rooms
            .iter()
            .enumerate()
            .map(|(ix, room)| {
                let id = room.id.clone();
                let joined = room.joined;
                let members = match room.members {
                    1 => "1 member".to_owned(),
                    n => format!("{n} members"),
                };
                div()
                    .id(("space-room", ix))
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_4()
                    .py_2()
                    // One height, with a button to join or without.
                    .min_h(target_size(36.) + px(17.))
                    .border_b_1()
                    .border_color(palette.border)
                    .hover_fade(
                        gpui::transparent_black(),
                        if joined && !room.space {
                            hover
                        } else {
                            gpui::transparent_black()
                        },
                    )
                    .when(joined && !room.space, |d| {
                        let id = id.clone();
                        d.cursor_pointer().on_click(
                            cx.listener(move |this, _, _, cx| {
                                this.open_conversation(id.clone(), cx)
                            }),
                        )
                    })
                    .child(avatar_or_image(
                        account.avatar_image(room.avatar.as_deref()),
                        &room.id.0,
                        &room.name,
                        36.,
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
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .child(
                                        div()
                                            .truncate()
                                            .t_name()
                                            .font_weight(FontWeight::MEDIUM)
                                            .child(room.name.clone()),
                                    )
                                    .when(room.space, |d| {
                                        d.child(icon(Icon::Layers, 12., palette.muted_foreground))
                                    }),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(12.))
                                    .line_height(px(16.))
                                    .text_color(palette.muted_foreground)
                                    .child(match &room.topic {
                                        Some(topic) => format!("{members} · {topic}"),
                                        None => members,
                                    }),
                            ),
                    )
                    .child(if joined {
                        div()
                            .flex_none()
                            .t_meta()
                            .text_color(palette.muted_foreground)
                            .child("Joined")
                            .into_any_element()
                    } else {
                        button(
                            gpui::ElementId::Name(format!("join-{}", room.id).into()),
                            "Join",
                            ButtonKind::Secondary,
                            palette,
                            cx.listener(move |this, _, _, cx| {
                                let id = id.0.clone();
                                this.chat.update(cx, |chat, _| chat.join(id));
                            }),
                        )
                        .flex_none()
                        .into_any_element()
                    })
            })
            .collect::<Vec<_>>();
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(
                div()
                    .flex()
                    .items_center()
                    .pl(button_inset(8.))
                    .pr_4()
                    .py_1()
                    .border_b_1()
                    .border_color(palette.border)
                    .child(icon_button(
                        "close-space-rooms",
                        Icon::ArrowLeft,
                        "Back to the conversations",
                        palette,
                        cx.listener(|this, _, _, cx| {
                            this.chat.update(cx, |chat, cx| chat.close_space_rooms(cx));
                        }),
                    ))
                    .child(
                        div()
                            .flex_1()
                            // Over the rooms' names, past their pictures.
                            .pl(px(64.) - button_inset(8.) - target_size(32.))
                            .truncate()
                            .t_name()
                            .font_weight(FontWeight::MEDIUM)
                            .child(format!("Rooms in {name}")),
                    ),
            )
            .child(
                div()
                    .id("space-rooms")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .children(rows)
                    .when(listing.loading, |d| {
                        d.child(
                            div()
                                .p_4()
                                .t_small()
                                .text_color(palette.muted_foreground)
                                .child("Loading rooms…"),
                        )
                    })
                    .when_some(listing.error.clone(), |d, error| {
                        d.child(
                            div()
                                .p_4()
                                .t_small()
                                .text_color(palette.destructive)
                                .child(format!("Couldn’t load the rooms: {error}")),
                        )
                    })
                    .when(
                        listing.rooms.is_empty() && !listing.loading && listing.error.is_none(),
                        |d| {
                            d.child(
                                div()
                                    .p_4()
                                    .t_small()
                                    .text_color(palette.muted_foreground)
                                    .child("This space lists no rooms."),
                            )
                        },
                    )
                    .when(listing.more && !listing.loading, |d| {
                        d.child(div().px_4().py_3().child(button(
                            "more-space-rooms",
                            "Load more rooms",
                            ButtonKind::Secondary,
                            palette,
                            cx.listener(|this, _, _, cx| {
                                this.chat.update(cx, |chat, cx| chat.more_space_rooms(cx));
                            }),
                        )))
                    }),
            )
            .into_any_element()
    }
}
