//! The rooms of a Matrix space, joined or not, to open or join, and what
//! the user may change about the space.

use anemo_core::{BackendCommand, ConversationCommand, ConversationId, RoomCommand, Space};
use gpui::{
    AnyElement, Context, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _,
};

use super::rooms::field_row;
use super::{AnemoApp, action_chip};
use crate::icons::{Icon, icon};
use crate::motion::HoverFadeExt as _;
use crate::state::{Account, SpaceEdit, SpaceRooms};
use crate::theme::{Palette, Type as _};
use crate::widgets::{
    ButtonKind, avatar_or_image, button, button_inset, icon_button, icon_button_in, target_size,
};
use crate::zoom::px;

impl AnemoApp {
    /// The rooms of a space, joined or not, in place of the conversation
    /// list.
    pub(super) fn render_space_rooms(
        &self,
        account: &Account,
        listing: &SpaceRooms,
        palette: &Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let space = account.spaces.iter().find(|s| s.id == listing.space);
        let name = space.map_or_else(|| listing.space.0.clone(), |s| s.name.clone());
        let can_edit = space.is_some_and(|s| s.can_edit);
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
                    .when(can_edit, |d| {
                        d.child(icon_button_in(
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
                        ))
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
            .children(
                space.map(|space| self.render_space_edit(space, listing, palette, window, cx)),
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

    /// What the user can change about the space, and the form for the
    /// change being made.
    fn render_space_edit(
        &self,
        space: &Space,
        listing: &SpaceRooms,
        palette: &Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> gpui::Div {
        let edits = [
            (SpaceEdit::Rooms, "Add rooms", Icon::Plus, space.can_edit),
            (
                SpaceEdit::Invite,
                "Invite",
                Icon::UserPlus,
                space.can_invite,
            ),
            (SpaceEdit::Name, "Rename", Icon::Pencil, space.can_rename),
            (SpaceEdit::Leave, "Leave", Icon::DoorOpen, true),
        ];
        let chips =
            edits
                .into_iter()
                .filter(|(_, _, _, can)| *can)
                .map(|(edit, label, glyph, _)| {
                    let on = listing.edit == Some(edit);
                    action_chip(
                        format!("space-{label}"),
                        label,
                        Some(icon(glyph, 14., palette.foreground)),
                        palette,
                    )
                    .when(on, |chip| {
                        chip.colors(palette.fill_selected, palette.fill_selected)
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.start_space_edit(edit, window, cx)
                    }))
                });
        let form = listing.edit.map(|edit| match edit {
            SpaceEdit::Rooms => self.render_outside_rooms(palette, cx),
            SpaceEdit::Name => field_row(
                "space-name",
                "New name",
                &self.rooms.space_name,
                "Rename",
                palette,
                window,
                cx,
                |this, _, cx| this.submit_space_edit(cx),
            )
            .into_any_element(),
            SpaceEdit::Invite => field_row(
                "space-invite",
                "User ID",
                &self.rooms.space_invite,
                "Invite",
                palette,
                window,
                cx,
                |this, _, cx| this.submit_space_edit(cx),
            )
            .into_any_element(),
            SpaceEdit::Leave => div()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .t_small()
                        .text_color(palette.foreground)
                        .child(format!("Leave {}? You stay in its rooms.", space.name)),
                )
                .child(div().flex().child(button(
                    "space-leave-confirm",
                    "Leave",
                    ButtonKind::Danger,
                    palette,
                    cx.listener(|this, _, _, cx| this.submit_space_edit(cx)),
                )))
                .into_any_element(),
        });
        div()
            .flex()
            .flex_col()
            .flex_none()
            .gap_2()
            .px_4()
            .py_2()
            .border_b_1()
            .border_color(palette.border)
            .child(div().flex().flex_wrap().gap_1().ml(px(-8.)).children(chips))
            .children(form)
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
                    .h(target_size(28.))
                    .flex_none(),
                )
        });
        div()
            .id("outside-rooms")
            .flex()
            .flex_col()
            .gap_1()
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
        let name = {
            let chat = self.chat.read(cx);
            chat.active()
                .zip(chat.space_rooms.as_ref())
                .and_then(|(a, listing)| a.spaces.iter().find(|s| s.id == listing.space))
                .map(|space| space.name.clone())
                .unwrap_or_default()
        };
        let field = match edit {
            SpaceEdit::Name => Some((self.rooms.space_name.clone(), name)),
            SpaceEdit::Invite => Some((self.rooms.space_invite.clone(), String::new())),
            SpaceEdit::Rooms | SpaceEdit::Leave => None,
        };
        if let Some((field, text)) = field {
            field.update(cx, |input, cx| {
                input.set_value(text, window, cx);
                input.focus(window, cx);
            });
        }
        self.chat
            .update(cx, |chat, cx| chat.toggle_space_edit(edit, cx));
    }

    /// Makes the change to the space the open form is for.
    pub(super) fn submit_space_edit(&mut self, cx: &mut Context<Self>) {
        let name = self.rooms.space_name.read(cx).value().trim().to_owned();
        let address = self.rooms.space_invite.read(cx).value().trim().to_owned();
        self.chat.update(cx, |chat, cx| {
            let Some(listing) = chat.space_rooms.as_mut() else {
                return;
            };
            let conversation = listing.space.clone();
            let command: BackendCommand = match listing.edit {
                Some(SpaceEdit::Name) if !name.is_empty() => {
                    RoomCommand::Rename { conversation, name }.into()
                }
                Some(SpaceEdit::Invite) if !address.is_empty() => RoomCommand::Invite {
                    conversation,
                    address,
                }
                .into(),
                Some(SpaceEdit::Leave) => {
                    ConversationCommand::LeaveConversation(conversation).into()
                }
                _ => return,
            };
            let leaving = listing.edit == Some(SpaceEdit::Leave);
            listing.edit = None;
            chat.send_active(command);
            if leaving {
                chat.close_space_rooms(cx);
            }
            cx.notify();
        });
    }
}
