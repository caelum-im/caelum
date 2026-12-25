//! The box under the account header: joining a room, adding a contact and
//! starting a group chat or a space.

use caelum_core::{Protocol, Space};
use gpui::{Context, Entity, IntoElement, ParentElement as _, Styled as _, Window, div};
use gpui_base::input::InputState;

use super::{CaelumApp, action_chip, rooms};
use crate::icons::{Icon, icon};
use crate::theme::{Palette, Type as _};
use crate::widgets::{ButtonKind, button, text_field};

/// What the box under the account header adds.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum AddBox {
    Room,
    Contact,
    /// A new group chat.
    Create,
    /// A new space.
    Space,
}

impl CaelumApp {
    pub(super) fn add_box_input(&self, kind: AddBox) -> &Entity<InputState> {
        match kind {
            AddBox::Room => &self.fields.join,
            AddBox::Contact => &self.fields.contact,
            AddBox::Create | AddBox::Space => &self.fields.create_name,
        }
    }

    /// An example address on the active account's network.
    pub(super) fn address_hint(&self, cx: &gpui::App) -> &'static str {
        match self.chat.read(cx).active().map(|a| a.protocol) {
            Some(Protocol::Matrix) => "@friend:example.org",
            _ => "friend@example.org",
        }
    }

    pub(super) fn toggle_add_box(
        &mut self,
        kind: AddBox,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.add_box = (self.add_box != Some(kind)).then_some(kind);
        if self.add_box.is_some() {
            let hint = self.address_hint(cx);
            match kind {
                AddBox::Contact => self
                    .fields
                    .contact
                    .update(cx, |s, cx| s.set_placeholder(hint, window, cx)),
                AddBox::Create | AddBox::Space => {
                    self.create_in_space = true;
                    self.fields
                        .create_invite
                        .update(cx, |s, cx| s.set_placeholder(hint, window, cx))
                }
                AddBox::Room => {}
            }
            self.add_box_input(kind)
                .update(cx, |s, cx| s.focus(window, cx));
        }
        cx.notify();
    }

    /// Joins the room or adds the contact the box under the account header
    /// names.
    pub(super) fn submit_add_box(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(kind) = self.add_box else {
            return;
        };
        let input = self.add_box_input(kind).clone();
        let target = input.read(cx).value().trim().to_string();
        if target.is_empty() {
            return;
        }
        self.chat.update(cx, |chat, cx| match kind {
            AddBox::Room => chat.look_at(target, cx),
            AddBox::Contact => chat.add_contact(target),
            AddBox::Create | AddBox::Space => {}
        });
        input.update(cx, |s, cx| s.set_value("", window, cx));
        self.add_box = None;
        cx.notify();
    }

    /// The space a new group chat can go in: the one whose rooms the list
    /// shows, if the user may change it.
    fn creating_in<'a>(&self, cx: &'a gpui::App) -> Option<&'a Space> {
        let chat = self.chat.read(cx);
        let chosen = chat.space.as_ref()?;
        let space = chat.active()?.spaces.iter().find(|s| &s.id == chosen)?;
        space.can_edit.then_some(space)
    }

    /// Creates the group chat or space the create box describes.
    pub(super) fn submit_create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
            .creating_in(cx)
            .filter(|_| self.create_in_space)
            .map(|space| space.id.clone());
        let new_space = self.add_box == Some(AddBox::Space);
        self.chat.update(cx, |chat, _| match new_space {
            true => chat.create_space(name, private, invite),
            false => chat.create_room(name, private, invite, space),
        });
        for input in [&self.fields.create_name, &self.fields.create_invite] {
            input.update(cx, |s, cx| s.set_value("", window, cx));
        }
        self.add_box = None;
        cx.notify();
    }

    /// The box for creating a group chat or a space: its name, who may
    /// join, and whom to invite.
    pub(super) fn render_create_box(
        &self,
        kind: AddBox,
        protocol: Protocol,
        palette: &Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let mut choices = div().flex().flex_wrap().gap_2();
        for (private, label) in [(true, "Private"), (false, "Public")] {
            let mut chip = action_chip(format!("create-{label}"), label, None, palette);
            if self.create_private == private {
                chip = chip
                    .colors(palette.primary, palette.primary_hover)
                    .press(palette.primary_pressed)
                    .text_color(palette.primary_foreground);
            }
            choices = choices.child(chip.on_click(cx.listener(move |this, _, _, cx| {
                this.create_private = private;
                cx.notify();
            })));
        }
        let space = self.creating_in(cx).filter(|_| kind == AddBox::Create);
        let in_space = space.filter(|_| self.create_in_space);
        let explanation = match (self.create_private, protocol) {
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
            (false, Protocol::Xmpp) => "Anyone can find the room on your server and join it.",
        };
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(text_field(
                "create-name",
                match kind {
                    AddBox::Space => "Space name",
                    _ => "Group chat name",
                },
                &self.fields.create_name,
                palette,
                window,
                cx,
            ))
            .child(choices)
            .children(space.map(|space| {
                let label = format!("In {}", space.name);
                let on = self.create_in_space;
                let mark = on.then(|| icon(Icon::Check, 14., palette.primary_foreground));
                let mut chip = action_chip("create-in-space".into(), label, mark, palette);
                if on {
                    chip = chip
                        .colors(palette.primary, palette.primary_hover)
                        .press(palette.primary_pressed)
                        .text_color(palette.primary_foreground);
                }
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
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        button(
                            "create-cancel",
                            "Cancel",
                            ButtonKind::Secondary,
                            palette,
                            cx.listener(|this, _, _, cx| {
                                this.add_box = None;
                                cx.notify();
                            }),
                        )
                        .flex_1(),
                    )
                    .child(
                        button(
                            "create-submit",
                            "Create",
                            ButtonKind::Primary,
                            palette,
                            cx.listener(|this, _, window, cx| this.submit_create(window, cx)),
                        )
                        .flex_1(),
                    ),
            )
    }
}
