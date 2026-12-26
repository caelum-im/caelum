// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! The menu of a conversation in the list: what can be done with it without
//! opening it.

use caelum_core::{
    Conversation, ConversationCommand, ConversationId, ConversationKind, ConversationTag,
    NotifyLevel,
};
use gpui::{
    Bounds, Context, IntoElement as _, ParentElement as _, Pixels, Point, Styled as _, div,
};

use super::{CaelumApp, MenuKind};
use crate::icons::Icon;
use crate::theme::{Palette, Type as _};
use crate::widgets::MenuItem;

impl CaelumApp {
    /// Opens `id`'s menu at `at`, as a right click or a held touch asks.
    pub(super) fn open_row_menu(
        &mut self,
        id: ConversationId,
        at: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        self.menu_row = Some(id);
        self.open.menu = Some((MenuKind::Row, Bounds::new(at, Default::default())));
        cx.notify();
    }

    /// Whether `id`'s menu is open.
    pub(super) fn row_menu_open_for(&self, id: &ConversationId) -> bool {
        self.open.menu.is_some_and(|(kind, _)| {
            matches!(
                kind,
                MenuKind::Row | MenuKind::RowNotify | MenuKind::RowLeave
            )
        }) && self.menu_row.as_ref() == Some(id)
    }

    /// Goes to another page of the open menu, where it is.
    fn turn_menu(
        &self,
        kind: MenuKind,
        cx: &Context<Self>,
    ) -> impl Fn(&mut gpui::Window, &mut gpui::App) + 'static {
        let entity = cx.entity();
        move |_, cx| {
            entity.update(cx, |this, cx| {
                if let Some((open, _)) = &mut this.open.menu {
                    *open = kind;
                }
                cx.notify();
            })
        }
    }

    /// The conversation [`Self::menu_row`].
    fn row_of_menu(&self, cx: &gpui::App) -> Option<Conversation> {
        let account = self.chat.read(cx).active()?;
        account.conversations.get(self.menu_row.as_ref()?).cloned()
    }

    /// Closes the menu and has the server do `command`.
    fn row_action(
        &self,
        command: ConversationCommand,
        cx: &Context<Self>,
    ) -> impl Fn(&mut gpui::Window, &mut gpui::App) + 'static {
        self.menu_action(cx, move |this, _, cx| {
            this.chat.read(cx).send_active(command.clone())
        })
    }

    pub(super) fn row_menu(&self, cx: &Context<Self>) -> Vec<MenuItem> {
        let Some(conversation) = self.row_of_menu(cx) else {
            return Vec::new();
        };
        let id = conversation.id.clone();
        let mut items = Vec::new();
        if self.chat.read(cx).capabilities().organize {
            let tag = |name: &'static str, glyph, label: &'static str, tag, on: bool| {
                let conversation = id.clone();
                let command = ConversationCommand::SetTag {
                    conversation,
                    tag,
                    on,
                };
                MenuItem::action(name, glyph, label, self.row_action(command, cx))
            };
            items.push(self.unread_item(&conversation, cx));
            items.push(match conversation.favourite {
                true => tag(
                    "row-favourite",
                    Icon::StarOff,
                    "Remove from favourites",
                    ConversationTag::Favourite,
                    false,
                ),
                false => tag(
                    "row-favourite",
                    Icon::Star,
                    "Add to favourites",
                    ConversationTag::Favourite,
                    true,
                ),
            });
            items.push(match conversation.low_priority {
                true => tag(
                    "row-low-priority",
                    Icon::ChevronsUp,
                    "Back to normal priority",
                    ConversationTag::LowPriority,
                    false,
                ),
                false => tag(
                    "row-low-priority",
                    Icon::ChevronsDown,
                    "Low priority",
                    ConversationTag::LowPriority,
                    true,
                ),
            });
        }
        items.push(MenuItem::action(
            "row-notify",
            Icon::Bell,
            "Notifications…",
            self.turn_menu(MenuKind::RowNotify, cx),
        ));
        if conversation.kind == ConversationKind::Group {
            items.push(MenuItem::Separator);
            items.push(MenuItem::danger(
                "row-leave",
                Icon::DoorOpen,
                format!("Leave {}…", conversation.name),
                self.turn_menu(MenuKind::RowLeave, cx),
            ));
        }
        items
    }

    /// Marks it unread, or read where it has something to read.
    fn unread_item(&self, conversation: &Conversation, cx: &Context<Self>) -> MenuItem {
        let id = conversation.id.clone();
        if conversation.looks_unread() {
            return MenuItem::action(
                "row-read",
                Icon::CheckCheck,
                "Mark as read",
                self.menu_action(cx, move |this, _, cx| {
                    this.chat
                        .update(cx, |chat, cx| chat.mark_conversation_read(&id, cx))
                }),
            );
        }
        MenuItem::action(
            "row-unread",
            Icon::CircleDot,
            "Mark as unread",
            self.menu_action(cx, move |this, window, cx| {
                let conversation = id.clone();
                let chat = this.chat.read(cx);
                chat.send_active(ConversationCommand::SetMarkedUnread {
                    conversation,
                    unread: true,
                });
                // Being read, it would not stay unread.
                if chat.active_conversation.as_ref() == Some(&id) {
                    this.close_open(window, cx);
                }
            }),
        )
    }

    /// What of the conversation notifies the user, the level it is at
    /// checked.
    pub(super) fn row_notify_menu(&self, cx: &Context<Self>) -> Vec<MenuItem> {
        let Some(conversation) = self.row_of_menu(cx) else {
            return Vec::new();
        };
        let levels = [
            (NotifyLevel::Default, "Default"),
            (NotifyLevel::All, "All messages"),
            (NotifyLevel::Mentions, "Mentions only"),
            (NotifyLevel::Off, "Off"),
        ];
        let mut items = vec![
            MenuItem::action(
                "row-notify-back",
                Icon::ArrowLeft,
                "Notifications",
                self.turn_menu(MenuKind::Row, cx),
            ),
            MenuItem::Separator,
        ];
        items.extend(levels.map(|(level, label)| {
            let command = ConversationCommand::SetNotify {
                conversation: conversation.id.clone(),
                level,
            };
            MenuItem::choice(
                format!("row-notify-{label}"),
                label,
                conversation.notify == level,
                self.row_action(command, cx),
            )
        }));
        items
    }

    /// Asks whether to leave the group chat.
    pub(super) fn row_leave_menu(&self, cx: &Context<Self>) -> Vec<MenuItem> {
        let Some(conversation) = self.row_of_menu(cx) else {
            return Vec::new();
        };
        let palette = Palette::get(cx);
        let question = self.leave_question(&conversation.name, cx);
        let id = conversation.id.clone();
        vec![
            MenuItem::Element(
                div()
                    .px_2()
                    .py_1()
                    .t_small()
                    .text_color(palette.muted_foreground)
                    .child(question)
                    .into_any_element(),
            ),
            MenuItem::danger(
                "row-leave-confirm",
                Icon::DoorOpen,
                "Leave",
                self.row_action(ConversationCommand::LeaveConversation(id), cx),
            ),
            MenuItem::action(
                "row-leave-cancel",
                Icon::X,
                "Cancel",
                self.turn_menu(MenuKind::Row, cx),
            ),
        ]
    }

    /// What leaving a group chat means, as a question.
    pub(super) fn leave_question(&self, name: &str, cx: &gpui::App) -> String {
        let everywhere = match self.chat.read(cx).capabilities().leaves_everywhere {
            true => " Your other devices leave it too.",
            false => "",
        };
        format!("Leave {name}? You will stop getting its messages.{everywhere}")
    }
}
