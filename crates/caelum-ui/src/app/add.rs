// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! The dialogs that join a room, add a contact and start a group chat or a
//! space.

use caelum_core::{Protocol, Space};
use gpui::{
    AnyElement, Context, Entity, InteractiveElement as _, IntoElement as _, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div,
};
use gpui_base::input::InputState;

use super::choice_chip;
use super::{CaelumApp, rooms};
use crate::icons::{Icon, icon};
use crate::layout::chip_row;
use crate::theme::{Palette, Type as _};
use crate::widgets::{ButtonKind, button, text_field};
use crate::words::words;
use crate::zoom::px;

/// What the dialog adds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum AddBox {
    Room,
    Contact,
    /// A new group chat.
    Create,
    /// A new space.
    Space,
    /// A new space inside the one being browsed.
    Subspace,
}

impl AddBox {
    /// What it is called in menus, and at its top.
    pub fn title(self, protocol: Protocol) -> String {
        let room = words(protocol).room;
        match (self, protocol) {
            (Self::Contact, Protocol::Matrix) => "Start a chat".into(),
            (Self::Contact, Protocol::Xmpp) => "Add a contact".into(),
            (Self::Room, _) => format!("Join a {room}"),
            (Self::Create, _) => format!("New {room}"),
            (Self::Space, _) => "New space".into(),
            (Self::Subspace, _) => "New subspace".into(),
        }
    }
}

impl CaelumApp {
    pub(super) fn add_box_input(&self, kind: AddBox) -> &Entity<InputState> {
        match kind {
            AddBox::Room => &self.fields.join,
            AddBox::Contact => &self.fields.contact,
            AddBox::Create | AddBox::Space | AddBox::Subspace => &self.fields.create_name,
        }
    }

    /// An example address on the active account's network.
    pub(super) fn address_hint(&self, cx: &gpui::App) -> &'static str {
        match self.chat.read(cx).active().map(|a| a.protocol) {
            Some(Protocol::Matrix) => "@friend:example.org",
            _ => "friend@example.org",
        }
    }

    pub(super) fn open_add_box(
        &mut self,
        kind: AddBox,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.add_box = Some(kind);
        self.open.menu = None;
        let hint = self.address_hint(cx);
        let join = match self.chat.read(cx).active().map(|a| a.protocol) {
            Some(Protocol::Matrix) => "#room:example.org",
            _ => "room@conference.example.org",
        };
        let (field, hint) = match kind {
            AddBox::Contact => (&self.fields.contact, hint),
            AddBox::Room => (&self.fields.join, join),
            AddBox::Create | AddBox::Space | AddBox::Subspace => {
                self.create_in_space = true;
                (&self.fields.create_invite, hint)
            }
        };
        field.update(cx, |s, cx| s.set_placeholder(hint, window, cx));
        self.add_box_input(kind)
            .update(cx, |s, cx| s.focus(window, cx));
        cx.notify();
    }

    /// Joins the room or adds the contact the dialog names.
    pub(super) fn submit_add_box(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(kind) = self.add_box else {
            return;
        };
        if matches!(kind, AddBox::Create | AddBox::Space | AddBox::Subspace) {
            return self.submit_create(window, cx);
        }
        let input = self.add_box_input(kind).clone();
        let target = input.read(cx).value().trim().to_string();
        if target.is_empty() {
            return;
        }
        self.chat.update(cx, |chat, cx| match kind {
            AddBox::Room => chat.look_at(target, cx),
            AddBox::Contact => chat.add_contact(target),
            AddBox::Create | AddBox::Space | AddBox::Subspace => {}
        });
        input.update(cx, |s, cx| s.set_value("", window, cx));
        self.add_box = None;
        cx.notify();
    }

    /// The space that what the dialog creates can go in, if the user may
    /// change it: for a group chat the one whose rooms the list shows, for
    /// a subspace the one being browsed.
    fn creating_in<'a>(&self, kind: AddBox, cx: &'a gpui::App) -> Option<&'a Space> {
        let chat = self.chat.read(cx);
        let chosen = match kind {
            AddBox::Create => chat.space.as_ref()?,
            AddBox::Subspace => &chat.space_rooms.as_ref()?.space,
            AddBox::Room | AddBox::Contact | AddBox::Space => return None,
        };
        let space = chat.active()?.spaces.iter().find(|s| &s.id == chosen)?;
        space.can_edit.then_some(space)
    }

    /// Creates the group chat or space the dialog describes.
    pub(super) fn submit_create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(kind) = self.add_box else {
            return;
        };
        let name = self.fields.create_name.read(cx).value().trim().to_string();
        if name.is_empty() {
            self.fields
                .create_name
                .update(cx, |s, cx| s.focus(window, cx));
            return;
        }
        let invite: Vec<String> = self
            .fields
            .create_invite
            .read(cx)
            .value()
            .split(|c: char| c == ',' || c.is_whitespace())
            .filter(|a| !a.is_empty())
            .map(str::to_owned)
            .collect();
        let private = self.create_private;
        let space = self
            .creating_in(kind, cx)
            .filter(|_| self.create_in_space || kind == AddBox::Subspace)
            .map(|space| space.id.clone());
        if kind == AddBox::Subspace && space.is_none() {
            // The space it was for is gone, or no longer the user's to
            // change: do not create one at the top instead.
            self.add_box = None;
            cx.notify();
            return;
        }
        self.chat.update(cx, |chat, _| match kind {
            AddBox::Space | AddBox::Subspace => chat.create_space(name, private, invite, space),
            _ => chat.create_room(name, private, invite, space),
        });
        for input in [&self.fields.create_name, &self.fields.create_invite] {
            input.update(cx, |s, cx| s.set_value("", window, cx));
        }
        self.add_box = None;
        cx.notify();
    }

    /// The dialog that adds something, if it is open.
    pub(super) fn render_add_box(
        &self,
        palette: &Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let kind = self.add_box?;
        let protocol = self.chat.read(cx).active()?.protocol;
        let form = match kind {
            AddBox::Room => self.render_join_form(protocol, palette, window, cx),
            AddBox::Contact => self.render_contact_form(protocol, palette, window, cx),
            AddBox::Create | AddBox::Space | AddBox::Subspace => {
                self.render_create_form(kind, protocol, palette, window, cx)
            }
        };
        let action = match (kind, protocol) {
            (AddBox::Room, Protocol::Matrix) => "Look up",
            (AddBox::Room, Protocol::Xmpp) => "Join",
            (AddBox::Contact, Protocol::Matrix) => "Chat",
            (AddBox::Contact, Protocol::Xmpp) => "Add",
            (AddBox::Create | AddBox::Space | AddBox::Subspace, _) => "Create",
        };
        let close = cx.listener(|this, _: &gpui::ClickEvent, _, cx| {
            this.add_box = None;
            cx.notify();
        });
        let buttons = div()
            .flex()
            .flex_none()
            .justify_end()
            .gap_2()
            .child(button(
                "add-box-close",
                "Cancel",
                ButtonKind::Ghost,
                palette,
                close,
            ))
            .child(button(
                "add-box-submit",
                action,
                ButtonKind::Primary,
                palette,
                cx.listener(|this, _, window, cx| this.submit_add_box(window, cx)),
            ));
        let overlay = div()
            .id("add-box-overlay")
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center();
        let card = div()
            .id("add-box")
            .flex()
            .flex_col()
            .gap_4()
            .w_full()
            .max_w(px(440.))
            .max_h_full()
            .p_5()
            .rounded(px(12.))
            .bg(palette.surface)
            .border_1()
            .border_color(palette.border)
            .shadow_lg()
            // Clicks inside the card stay in it.
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .flex_none()
                    .t_title()
                    .text_color(palette.foreground)
                    .child(kind.title(protocol)),
            )
            .child(
                form.id("add-box-form")
                    .flex()
                    .flex_col()
                    .gap_3()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll(),
            )
            .child(buttons);
        Some(
            self.hooks
                .pad_dialog(overlay, 16.)
                .bg(gpui::black().opacity(0.5))
                .occlude()
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.add_box = None;
                        cx.notify();
                    }),
                )
                .child(card)
                .into_any_element(),
        )
    }

    /// The address of a room to join, or the way to those the server lists.
    fn render_join_form(
        &self,
        protocol: Protocol,
        palette: &Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> gpui::Div {
        let label = match protocol {
            Protocol::Matrix => "Room ID or alias",
            Protocol::Xmpp => "Address",
        };
        let browse = super::action_chip(
            "add-box-browse".into(),
            format!("Browse public {}", words(protocol).rooms),
            Some(icon(Icon::Globe, 14., palette.foreground)),
            palette,
        )
        .colors(palette.muted, palette.fill_selected)
        .on_click(cx.listener(|this, _, window, cx| this.open_directory(window, cx)));
        div()
            .child(text_field(
                "add-box-field",
                label,
                &self.fields.join,
                palette,
                window,
                cx,
            ))
            .child(div().flex().child(browse))
    }

    /// The address of a person, with those the server knows by what is
    /// typed.
    fn render_contact_form(
        &self,
        protocol: Protocol,
        palette: &Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> gpui::Div {
        let label = match protocol {
            Protocol::Matrix => "User ID, or a name to look for",
            Protocol::Xmpp => "Contact's address",
        };
        let matches = protocol.capabilities().user_directory.then(|| {
            self.render_user_matches(
                &self.fields.contact,
                "contact-match",
                palette,
                cx,
                |this, member, window, cx| {
                    this.fields.contact.update(cx, |input, cx| {
                        input.set_value(member.id.clone(), window, cx)
                    });
                    this.submit_add_box(window, cx);
                },
            )
        });
        div()
            .child(text_field(
                "add-box-field",
                label,
                &self.fields.contact,
                palette,
                window,
                cx,
            ))
            .children(matches.flatten())
    }

    /// What a new group chat or space is: its name, who may join, and whom to
    /// invite.
    fn render_create_form(
        &self,
        kind: AddBox,
        protocol: Protocol,
        palette: &Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> gpui::Div {
        let mut choices = chip_row();
        for (private, label) in [(true, "Private"), (false, "Public")] {
            let on = self.create_private == private;
            let chip = choice_chip(format!("create-{label}"), label, None, on, palette);
            choices = choices.child(chip.on_click(cx.listener(move |this, _, _, cx| {
                this.create_private = private;
                cx.notify();
            })));
        }
        let parent = self.creating_in(kind, cx);
        // A subspace has to be in its space: nothing to choose.
        let space = parent.filter(|_| kind == AddBox::Create);
        let in_space = space.filter(|_| self.create_in_space);
        let explanation = match (self.create_private, protocol) {
            _ if kind == AddBox::Subspace => match self.create_private {
                true => "Members of the space it is in and people you invite can join.",
                false => "Anyone with its address can join.",
            },
            _ if kind == AddBox::Space => match self.create_private {
                true => "A space groups rooms. Only people you invite can join this one.",
                false => "A space groups rooms. Anyone with this one's address can join it.",
            },
            (true, Protocol::Matrix) if in_space.is_some() => {
                "Members of the space and people you invite can join, and messages are \
                 end-to-end encrypted."
            }
            (true, Protocol::Matrix) => {
                "Only people you invite can join, and messages are \
                                         end-to-end encrypted."
            }
            (true, Protocol::Xmpp) => {
                "Only members can join, and everyone sees each other's \
                                       address, so messages can be encrypted with OMEMO."
            }
            (false, Protocol::Matrix) => "Anyone with the room's address can join.",
            (false, Protocol::Xmpp) => "Anyone can find it on your server and join.",
        };
        div()
            .child(text_field(
                "create-name",
                "Name",
                &self.fields.create_name,
                palette,
                window,
                cx,
            ))
            .child(choices)
            .children(parent.filter(|_| kind == AddBox::Subspace).map(|parent| {
                div()
                    .t_small()
                    .text_color(palette.foreground)
                    .child(format!("In {}", parent.name))
            }))
            .children(space.map(|space| {
                let label = format!("In {}", space.name);
                let on = self.create_in_space;
                let mark = on.then(|| icon(Icon::Check, 14., palette.primary_foreground));
                let chip = choice_chip("create-in-space".into(), label, mark, on, palette);
                div()
                    .flex()
                    .child(chip.on_click(cx.listener(move |this, _, _, cx| {
                        this.create_in_space = !on;
                        cx.notify();
                    })))
            }))
            .child(
                div()
                    .t_meta()
                    .text_color(palette.muted_foreground)
                    .child(explanation),
            )
            .child(text_field(
                "create-invite",
                "Invite (optional; separate with commas)",
                &self.fields.create_invite,
                palette,
                window,
                cx,
            ))
            .children(
                protocol
                    .capabilities()
                    .user_directory
                    .then(|| {
                        self.render_user_matches(
                            &self.fields.create_invite,
                            "create-invite-match",
                            palette,
                            cx,
                            |this, member, window, cx| {
                                let input = this.fields.create_invite.clone();
                                rooms::complete_address(&input, &member.id, window, cx);
                            },
                        )
                    })
                    .flatten(),
            )
    }
}
