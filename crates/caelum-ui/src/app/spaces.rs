// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! The rooms of a Matrix space, joined or not, to open or join, and what
//! the user may change about the space.

use caelum_core::{
    BackendCommand, ConversationCommand, ConversationId, RoomCommand, Space, SpaceChild,
};
use gpui::{
    AnyElement, Context, Entity, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _,
};
use gpui_base::input::InputState;

use super::add::AddBox;
use super::page::{RoomsPage, member_count};
use super::rooms::field_row;
use super::{CaelumApp, choice_chip};
use crate::icons::{Icon, icon};
use crate::layout::{Edge as _, chip_row, row_gap};
use crate::motion::HoverFadeExt as _;
use crate::state::{Account, SpaceEdit, SpaceRooms};
use crate::theme::space;
use crate::theme::{Palette, Type as _};
use crate::widgets::{
    ButtonKind, avatar_or_image, button, icon_button, icon_button_in, selectable, target_size,
};
use crate::zoom::px;

/// A change to the space being browsed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SpaceChange {
    Name,
    Topic,
    Invite,
    Leave,
}

impl CaelumApp {
    /// The rooms of a space, joined or not, and what the user may do with
    /// it.
    pub(super) fn space_page(
        &self,
        account: &Account,
        listing: &SpaceRooms,
        palette: &Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> RoomsPage {
        let space = account.spaces.iter().find(|s| s.id == listing.space);
        let name = space.map_or_else(|| listing.space.0.clone(), |s| s.name.clone());
        let can_edit = space.is_some_and(|s| s.can_edit);
        let ordering = can_edit && listing.edit == Some(SpaceEdit::Order);
        let last = listing.rooms.len().saturating_sub(1);
        let hover = palette.accent;
        let rows = listing
            .rooms
            .iter()
            .enumerate()
            .map(|(ix, room)| {
                let id = room.id.clone();
                let joined = room.joined;
                let members = member_count(room.members).to_string();
                let members = match room.suggested {
                    true => format!("Suggested · {members}"),
                    false => members,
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
                    .hover_fade(gpui::transparent_black(), hover)
                    .cursor_pointer()
                    .on_click(cx.listener({
                        let id = id.clone();
                        move |this, _, window, cx| match joined {
                            true => this.open_known(id.clone(), window, cx),
                            false => this
                                .chat
                                .update(cx, |chat, cx| chat.look_at(id.0.clone(), cx)),
                        }
                    }))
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
                                    .t_small()
                                    .text_color(palette.muted_foreground)
                                    .child(match &room.topic {
                                        Some(topic) => format!("{members} · {topic}"),
                                        None => members,
                                    }),
                            ),
                    )
                    .child(if ordering {
                        self.render_room_order(ix, last, room, palette, cx)
                    } else if joined {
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
                            cx.listener({
                                let id = id.clone();
                                move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    let id = id.0.clone();
                                    this.chat.update(cx, |chat, _| chat.join(id));
                                }
                            }),
                        )
                        .flex_none()
                        .into_any_element()
                    })
                    .when(can_edit && !ordering, |d| {
                        d.child(
                            icon_button_in(
                                gpui::ElementId::Name(format!("unlist-{}", room.id).into()),
                                Icon::X,
                                14.,
                                palette.muted_foreground,
                                "Take it out of the space",
                                palette,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.list_in_space(id.clone(), false, cx);
                                }),
                            )
                            .icon_at_end(),
                        )
                    })
                    .into_any_element()
            })
            .collect::<Vec<_>>();
        let editing = listing.edit == Some(SpaceEdit::Settings);
        let settings = icon_button(
            "space-settings",
            Icon::Settings,
            "Space settings",
            palette,
            cx.listener(|this, _, window, cx| {
                this.start_space_edit(SpaceEdit::Settings, window, cx)
            }),
        )
        .selected(editing)
        .when(editing, |button| {
            button.colors(palette.fill_selected, palette.fill_selected)
        });
        RoomsPage {
            title: name,
            actions: space.map(|_| settings).into_iter().collect(),
            top: div().children(
                space.map(|space| self.render_space_top(space, listing, palette, window, cx)),
            ),
            rows,
            loading: listing.loading,
            error: listing.error.clone(),
            nothing: "This space lists no rooms.".into(),
            more: listing.more,
        }
    }

    /// The buttons that move a room in its space's list, and suggest it.
    fn render_room_order(
        &self,
        ix: usize,
        last: usize,
        room: &SpaceChild,
        palette: &Palette,
        cx: &Context<Self>,
    ) -> AnyElement {
        let step = |glyph: Icon, label: &'static str, up: bool, can: bool| {
            let id = room.id.clone();
            icon_button_in(
                gpui::ElementId::Name(format!("{label}-{}", room.id).into()),
                glyph,
                16.,
                match can {
                    true => palette.foreground,
                    false => palette.muted_foreground.opacity(0.4),
                },
                label,
                palette,
                cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.chat
                        .update(cx, |chat, cx| chat.move_space_room(&id, up, cx));
                }),
            )
        };
        let suggested = room.suggested;
        let id = room.id.clone();
        div()
            .flex()
            .flex_none()
            .icon_at_end()
            .child(icon_button_in(
                gpui::ElementId::Name(format!("suggest-{}", room.id).into()),
                if suggested { Icon::StarOff } else { Icon::Star },
                16.,
                palette.foreground,
                if suggested {
                    "Stop suggesting it"
                } else {
                    "Suggest it to members"
                },
                palette,
                cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.chat
                        .update(cx, |chat, cx| chat.suggest_space_room(&id, !suggested, cx));
                }),
            ))
            .child(step(Icon::ChevronUp, "Move up", true, ix > 0))
            .child(step(Icon::ChevronDown, "Move down", false, ix < last))
            .into_any_element()
    }

    /// Lists a room in the space being browsed, or takes it out.
    fn list_in_space(&self, room: ConversationId, listed: bool, cx: &mut Context<Self>) {
        self.chat.update(cx, |chat, cx| {
            if let Some(listing) = &chat.space_rooms {
                let space = listing.space.clone();
                chat.send_active(RoomCommand::SetInSpace {
                    space,
                    room,
                    listed,
                });
            }
            cx.notify();
        });
    }

    /// What the space is about and what the user can do with it, with the
    /// form for what they are doing.
    fn render_space_top(
        &self,
        space: &Space,
        listing: &SpaceRooms,
        palette: &Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> gpui::Div {
        let edits = [
            (
                SpaceEdit::Invite,
                "Invite",
                Icon::UserPlus,
                space.can_invite,
            ),
            (SpaceEdit::Rooms, "Add rooms", Icon::Plus, space.can_edit),
            (
                SpaceEdit::Order,
                "Arrange",
                Icon::ListOrdered,
                space.can_edit && !listing.rooms.is_empty(),
            ),
        ];
        let chips: Vec<_> = edits
            .into_iter()
            .filter(|(_, _, _, can)| *can)
            .map(|(edit, label, glyph, _)| {
                let on = listing.edit == Some(edit);
                let ink = match on {
                    true => palette.primary_foreground,
                    false => palette.foreground,
                };
                choice_chip(
                    format!("space-{label}"),
                    label,
                    Some(icon(glyph, 14., ink)),
                    on,
                    palette,
                )
                .on_click(
                    cx.listener(move |this, _, window, cx| this.start_space_edit(edit, window, cx)),
                )
            })
            .chain(space.can_edit.then(|| {
                choice_chip(
                    "space-new-subspace".into(),
                    "New subspace",
                    Some(icon(Icon::Layers, 14., palette.foreground)),
                    false,
                    palette,
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    this.open_add_box(AddBox::Subspace, window, cx)
                }))
            }))
            .collect();
        let hint = |text: &'static str| {
            div()
                .t_small()
                .text_color(palette.muted_foreground)
                .child(text)
                .into_any_element()
        };
        let form = listing.edit.map(|edit| match edit {
            SpaceEdit::Rooms => self.render_outside_rooms(palette, cx),
            SpaceEdit::Order => {
                hint("Everyone in the space sees this order. The star suggests a room to them.")
            }
            SpaceEdit::Invite => field_row(
                "space-invite",
                "User ID",
                &self.rooms.space_invite,
                "Invite",
                palette,
                window,
                cx,
                |this, _, cx| this.submit_space_change(SpaceChange::Invite, cx),
            )
            .into_any_element(),
            SpaceEdit::Settings => self
                .render_space_settings(space, palette, window, cx)
                .into_any_element(),
            SpaceEdit::Leave => self
                .render_leave_space(space, palette, cx)
                .into_any_element(),
        });
        let nothing = space.topic.is_none() && chips.is_empty() && form.is_none();
        div()
            .flex()
            .flex_col()
            .gap_4()
            .when(!nothing, |d| {
                d.px_4().py_4().border_b_1().border_color(palette.border)
            })
            .children(space.topic.clone().map(|topic| {
                selectable("space-topic-text", topic)
                    .t_body()
                    .text_color(palette.foreground)
            }))
            .when(!chips.is_empty(), |d| d.child(chip_row().children(chips)))
            .children(form)
    }

    /// What the user may change about the space itself, and the way out of
    /// it.
    fn render_space_settings(
        &self,
        space: &Space,
        palette: &Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> gpui::Div {
        let field = |id, label, input, action, change| {
            field_row(
                id,
                label,
                input,
                action,
                palette,
                window,
                cx,
                move |this, _, cx| this.submit_space_change(change, cx),
            )
        };
        let picture = space
            .can_set_avatar
            .then(|| self.render_space_picture(space, palette, cx));
        let name = space.can_rename.then(|| {
            let input = &self.rooms.space_name;
            field("space-name", "Name", input, "Rename", SpaceChange::Name)
        });
        let topic = space.can_set_topic.then(|| {
            let input = &self.rooms.space_topic;
            field("space-topic", "Topic", input, "Set", SpaceChange::Topic)
        });
        let leave = button(
            "space-leave",
            "Leave this space…",
            ButtonKind::Danger,
            palette,
            cx.listener(|this, _, window, cx| this.start_space_edit(SpaceEdit::Leave, window, cx)),
        );
        div()
            .flex()
            .flex_col()
            .gap_4()
            .children(picture)
            .children(name)
            .children(topic)
            .child(div().flex().child(leave))
    }

    /// Asks before leaving the space.
    fn render_leave_space(
        &self,
        space: &Space,
        palette: &Palette,
        cx: &Context<Self>,
    ) -> gpui::Div {
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .t_small()
                    .text_color(palette.foreground)
                    .child(format!("Leave {}? You stay in its rooms.", space.name)),
            )
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(button(
                        "space-leave-cancel",
                        "Cancel",
                        ButtonKind::Outline,
                        palette,
                        cx.listener(|this, _, window, cx| {
                            this.start_space_edit(SpaceEdit::Settings, window, cx)
                        }),
                    ))
                    .child(button(
                        "space-leave-confirm",
                        "Leave",
                        ButtonKind::Danger,
                        palette,
                        cx.listener(|this, _, _, cx| {
                            this.submit_space_change(SpaceChange::Leave, cx)
                        }),
                    )),
            )
    }

    /// The space's picture, with buttons to change or remove it.
    fn render_space_picture(
        &self,
        space: &Space,
        palette: &Palette,
        cx: &Context<Self>,
    ) -> AnyElement {
        let image = self
            .chat
            .read(cx)
            .active()
            .and_then(|account| account.avatar_image(space.avatar.as_deref()));
        let has = space.avatar.is_some();
        let id = space.id.clone();
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(avatar_or_image(
                image,
                &space.id.0,
                &space.name,
                48.,
                palette,
            ))
            .child(button(
                "space-picture",
                if has {
                    "Change picture"
                } else {
                    "Choose a picture"
                },
                ButtonKind::Secondary,
                palette,
                cx.listener({
                    let id = id.clone();
                    move |this, _, _, cx| this.pick_picture_of(id.clone(), cx)
                }),
            ))
            .when(has, |d| {
                d.child(button(
                    "space-picture-remove",
                    "Remove",
                    ButtonKind::Secondary,
                    palette,
                    cx.listener(move |this, _, _, cx| {
                        let conversation = id.clone();
                        this.chat.update(cx, |chat, _| {
                            chat.send_active(RoomCommand::SetRoomAvatar {
                                conversation,
                                path: None,
                            })
                        });
                    }),
                ))
            })
            .into_any_element()
    }

    /// The user's rooms that the space does not list, to add them.
    fn render_outside_rooms(&self, palette: &Palette, cx: &Context<Self>) -> AnyElement {
        let outside = self.chat.read(cx).rooms_outside_space();
        if outside.is_empty() {
            return div()
                .t_small()
                .text_color(palette.muted_foreground)
                .child("It lists all your rooms.")
                .into_any_element();
        }
        let rows = outside.into_iter().map(|(id, name)| {
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .t_small()
                        .text_color(palette.foreground)
                        .child(name),
                )
                .child(
                    button(
                        gpui::ElementId::Name(format!("space-add-{id}").into()),
                        "Add",
                        ButtonKind::Secondary,
                        palette,
                        cx.listener(move |this, _, _, cx| this.list_in_space(id.clone(), true, cx)),
                    )
                    .tap_height(space::CHIP)
                    .flex_none(),
                )
        });
        div()
            .id("outside-rooms")
            .flex()
            .flex_col()
            .gap(row_gap(space::CHIP, 4.))
            .max_h(px(220.))
            .overflow_y_scroll()
            .children(rows)
            .into_any_element()
    }

    pub(super) fn start_space_edit(
        &mut self,
        edit: SpaceEdit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (name, topic) = {
            let chat = self.chat.read(cx);
            chat.active()
                .zip(chat.space_rooms.as_ref())
                .and_then(|(a, listing)| a.spaces.iter().find(|s| s.id == listing.space))
                .map(|space| {
                    let topic = space.topic.clone().unwrap_or_default();
                    (space.name.clone(), topic)
                })
                .unwrap_or_default()
        };
        let mut fill = |field: &Entity<InputState>, text, focus: bool| {
            field.update(cx, |input, cx| {
                input.set_value(text, window, cx);
                if focus {
                    input.focus(window, cx);
                }
            })
        };
        match edit {
            SpaceEdit::Settings => {
                fill(&self.rooms.space_name, name, false);
                fill(&self.rooms.space_topic, topic, false);
            }
            SpaceEdit::Invite => fill(&self.rooms.space_invite, String::new(), true),
            SpaceEdit::Rooms | SpaceEdit::Order | SpaceEdit::Leave => {}
        }
        self.chat
            .update(cx, |chat, cx| chat.toggle_space_edit(edit, cx));
    }

    /// Makes a change to the space being browsed, with what its field holds.
    pub(super) fn submit_space_change(&mut self, change: SpaceChange, cx: &mut Context<Self>) {
        let Some(conversation) = self
            .chat
            .read(cx)
            .space_rooms
            .as_ref()
            .map(|l| l.space.clone())
        else {
            return;
        };
        let typed = |input: &Entity<InputState>| input.read(cx).value().trim().to_owned();
        let command: BackendCommand = match change {
            SpaceChange::Name => {
                let name = typed(&self.rooms.space_name);
                if name.is_empty() {
                    return;
                }
                RoomCommand::Rename { conversation, name }.into()
            }
            SpaceChange::Topic => {
                let topic = typed(&self.rooms.space_topic);
                RoomCommand::SetTopic {
                    conversation,
                    topic,
                }
                .into()
            }
            SpaceChange::Invite => {
                let address = typed(&self.rooms.space_invite);
                if address.is_empty() {
                    return;
                }
                RoomCommand::Invite {
                    conversation,
                    address,
                }
                .into()
            }
            SpaceChange::Leave => ConversationCommand::LeaveConversation(conversation).into(),
        };
        // The settings stay, for what else is typed there.
        let done = matches!(change, SpaceChange::Invite | SpaceChange::Leave);
        self.chat.update(cx, |chat, cx| {
            chat.send_active(command);
            if let Some(listing) = chat.space_rooms.as_mut().filter(|_| done) {
                listing.edit = None;
            }
            cx.notify();
        });
        if change == SpaceChange::Leave {
            self.close_page(cx);
        }
    }
}
