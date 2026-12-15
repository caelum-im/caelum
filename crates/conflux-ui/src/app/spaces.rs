//! Matrix spaces in the sidebar: a row to show one space's rooms at a
//! time, and a list of a space's rooms to join.

use crate::widgets::Button;
use conflux_core::{ConversationId, Space};
use gpui::{
    AnyElement, Context, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, div, prelude::FluentBuilder as _, px,
};

use super::ConfluxApp;
use crate::icons::{Icon, icon};
use crate::motion::HoverFadeExt as _;
use crate::state::{Account, SpaceRooms};
use crate::theme::{Palette, Type as _};
use crate::widgets::{ButtonKind, avatar_or_image, button, icon_button};

impl ConfluxApp {
    /// Chips to show all conversations or one space's; under a chosen
    /// space, its own spaces and a way to see all its rooms.
    pub(super) fn render_space_filter(
        &self,
        account: &Account,
        chosen: Option<&ConversationId>,
        palette: &Palette,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        if account.spaces.is_empty() {
            return None;
        }
        let top_level: Vec<&Space> = account.spaces.iter().filter(|s| s.level == 0).collect();
        // The space at the top that holds the one chosen.
        let parent = chosen.and_then(|chosen| {
            top_level
                .iter()
                .find(|s| &s.id == chosen || s.rooms.contains(chosen))
                .copied()
        });
        let chip = |id: String, label: String, image: Option<AnyElement>, on: bool| {
            let hover = palette.accent;
            Button::new(gpui::ElementId::Name(id.into()))
                .accessibility_label(label.clone())
                .flex()
                .flex_none()
                .items_center()
                .gap_1()
                .px_2()
                .h(crate::widgets::target_size(30.))
                .rounded_full()
                .border_1()
                .border_color(if on { palette.brand } else { palette.border })
                .t_small()
                .when(on, |d| d.font_weight(FontWeight::MEDIUM))
                .text_color(palette.foreground)
                .cursor_pointer()
                .hover_fade(
                    if on {
                        palette.brand_wash
                    } else {
                        palette.background
                    },
                    hover,
                )
                .children(image)
                .child(div().max_w(px(140.)).truncate().child(label))
        };
        let space_chip = |space: &Space| {
            let id = space.id.clone();
            let image = avatar_or_image(
                account.avatar_image(space.avatar.as_deref()),
                &space.id.0,
                &space.name,
                20.,
                palette,
            );
            chip(
                format!("space-{}", space.id),
                space.name.clone(),
                Some(image),
                chosen == Some(&space.id),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                let id = id.clone();
                this.chat
                    .update(cx, |chat, cx| chat.select_space(Some(id), cx));
            }))
        };
        let mut row = div().id("spaces").flex().gap_1().overflow_x_scroll().child(
            chip("space-all".into(), "All".into(), None, chosen.is_none()).on_click(cx.listener(
                |this, _, _, cx| {
                    this.chat.update(cx, |chat, cx| chat.select_space(None, cx));
                },
            )),
        );
        for space in &top_level {
            row = row.child(space_chip(space));
            if parent.is_none_or(|p| p.id != space.id) {
                continue;
            }
            // Inside the chosen space, right after it on the same row: its
            // own spaces and a way to see all its rooms.
            row = row.child(div().flex().flex_none().items_center().child(icon(
                Icon::ChevronRight,
                14.,
                palette.muted_foreground,
            )));
            // A space inside two others is listed under each.
            let mut seen = std::collections::HashSet::new();
            for inner in account
                .spaces
                .iter()
                .filter(|s| s.level > 0 && space.rooms.contains(&s.id) && seen.insert(s.id.clone()))
            {
                row = row.child(space_chip(inner));
            }
            let browsed = chosen.cloned().unwrap_or_else(|| space.id.clone());
            row = row.child(
                chip(
                    "space-browse".into(),
                    "All rooms".into(),
                    Some(icon(Icon::LayoutGrid, 14., palette.foreground).into_any_element()),
                    false,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    let space = browsed.clone();
                    this.chat
                        .update(cx, |chat, cx| chat.browse_space(space, cx));
                })),
            );
        }
        Some(row.into_any_element())
    }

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
                    .px_3()
                    .py_2()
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
                                    .text_xs()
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
                            .text_xs()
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
                    .gap_2()
                    .px_2()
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
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD)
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
                                .text_sm()
                                .text_color(palette.muted_foreground)
                                .child("Loading rooms…"),
                        )
                    })
                    .when_some(listing.error.clone(), |d, error| {
                        d.child(
                            div()
                                .p_4()
                                .text_sm()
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
                                    .text_sm()
                                    .text_color(palette.muted_foreground)
                                    .child("This space lists no rooms."),
                            )
                        },
                    )
                    .when(listing.more && !listing.loading, |d| {
                        d.child(div().p_3().child(button(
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
