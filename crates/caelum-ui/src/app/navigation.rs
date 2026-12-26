// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Going between conversations and threads, and Back out of them.

use caelum_core::ConversationKind;
use gpui::{Context, Window};

use super::CaelumApp;

/// The visible layer that owns the next system Back action.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum BackTarget {
    /// The picture shown over the window.
    Viewer,
    /// The call over the window.
    Call,
    Menu,
    About,
    Security,
    Settings,
    Report,
    RoomForm,
    Preview,
    AddBox,
    RoomSettings,
    /// A space's rooms, or a server's.
    Page,
    SignIn,
    AddAccount,
    Chat,
    SignOut,
}

impl CaelumApp {
    pub(super) fn open_conversation(
        &mut self,
        id: caelum_core::ConversationId,
        cx: &mut Context<Self>,
    ) {
        let chat = self.chat.read(cx);
        if chat.active_conversation.as_ref() == Some(&id)
            && chat.thread.is_none()
            && chat.thread_list.is_none()
        {
            return;
        }
        self.open = Default::default();
        let unread = chat
            .active()
            .and_then(|a| a.conversations.get(&id))
            .map_or(0, |c| c.unread);
        self.messages.start(unread);
        self.chat
            .update(cx, |chat, cx| chat.open_conversation(id, cx));
        self.sync_timeline(cx);
    }

    /// Asks for the open group chat's members, for the list beside it.
    pub(super) fn load_members(&mut self, cx: &mut Context<Self>) {
        let chat = self.chat.read(cx);
        let group = chat
            .active()
            .zip(chat.active_conversation.as_ref())
            .and_then(|(account, id)| account.conversations.get(id))
            .is_some_and(|c| c.kind == ConversationKind::Group && !c.pending());
        if group && self.show_members && chat.open_members().is_none() {
            self.chat.update(cx, |chat, _| chat.list_members());
        }
    }

    /// Shows the thread a message starts, or would start, in place of the
    /// conversation's timeline.
    pub(super) fn open_thread(
        &mut self,
        root: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.leave_timeline(window, cx);
        self.chat.update(cx, |chat, cx| chat.open_thread(root, cx));
        self.sync_timeline(cx);
    }

    /// Back from the open thread to its conversation.
    pub(super) fn close_thread(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.leave_timeline(window, cx);
        self.chat.update(cx, |chat, cx| chat.close_thread(cx));
        self.sync_timeline(cx);
    }

    /// Forgets what referred to the messages shown, which another timeline
    /// is about to replace.
    pub(super) fn leave_timeline(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.open.editing.is_some() {
            self.cancel_editing(window, cx);
        }
        self.close_message_menu(cx);
        self.open.jumped = None;
        self.open.seeking = None;
        self.open.replying_to = None;
        self.messages.clear();
    }

    pub(super) fn back_target(&self, cx: &gpui::App) -> Option<BackTarget> {
        let chat = self.chat.read(cx);
        let signed_in = chat.signed_in().next().is_some();
        if self.viewing() {
            Some(BackTarget::Viewer)
        } else if self.call_fills(cx) {
            Some(BackTarget::Call)
        } else if self.open.menu.is_some() {
            Some(BackTarget::Menu)
        } else if self.about.read(cx).is_open() {
            Some(BackTarget::About)
        } else if signed_in && self.security.read(cx).dialog_account(chat).is_some() {
            Some(BackTarget::Security)
        } else if signed_in && self.settings.read(cx).is_open() {
            Some(BackTarget::Settings)
        } else if signed_in && self.rooms.report.is_some() {
            Some(BackTarget::Report)
        } else if signed_in && chat.room_form.is_some() {
            Some(BackTarget::RoomForm)
        } else if signed_in && chat.previewed.is_some() {
            Some(BackTarget::Preview)
        } else if signed_in && self.add_box.is_some() {
            Some(BackTarget::AddBox)
        } else if signed_in && self.open.show_settings {
            Some(BackTarget::RoomSettings)
        } else if !signed_in || self.adding_account {
            if self.login.read(cx).pending {
                Some(BackTarget::SignIn)
            } else {
                signed_in.then_some(BackTarget::AddAccount)
            }
        } else if chat.active_conversation.is_some() {
            Some(BackTarget::Chat)
        } else if chat.page_open() {
            Some(BackTarget::Page)
        } else {
            self.confirm_sign_out.then_some(BackTarget::SignOut)
        }
    }

    pub(super) fn system_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(target) = self.back_target(cx) else {
            return;
        };
        window.blur(cx);
        match target {
            BackTarget::Viewer => self.close_viewer(cx),
            BackTarget::Call => self.call.update(cx, |call, cx| call.set_full(false, cx)),
            BackTarget::Menu => {
                self.open.menu = None;
                self.open.confirm_delete = false;
            }
            BackTarget::About => self.about.update(cx, |panel, cx| panel.back(cx)),
            BackTarget::Security => self.security.update(cx, |panel, cx| panel.back(cx)),
            BackTarget::Settings => {
                let narrow = crate::zoom::viewport_width(window) < super::WIDE_LAYOUT;
                self.settings.update(cx, |panel, cx| panel.back(narrow, cx))
            }
            BackTarget::Report => self.rooms.report = None,
            BackTarget::RoomForm => self.chat.update(cx, |chat, cx| chat.close_room_form(cx)),
            BackTarget::Preview => self.chat.update(cx, |chat, cx| chat.close_preview(cx)),
            BackTarget::Page => self.close_page(cx),
            BackTarget::SignIn => self.login.update(cx, |login, cx| login.cancel_pending(cx)),
            BackTarget::AddAccount => self.adding_account = false,
            BackTarget::SignOut => self.confirm_sign_out = false,
            BackTarget::AddBox => self.add_box = None,
            BackTarget::RoomSettings => self.room_settings_back(window, cx),
            BackTarget::Chat => {
                if self.open.emoji.is_some() && self.picker.editor.is_some() {
                    self.picker.editor = None;
                } else if self.open.emoji.is_some() {
                    self.open.emoji = None;
                } else if self.chat.read(cx).search.is_some() {
                    self.close_search(cx);
                } else if self.open.jumped.is_some() {
                    self.open.jumped = None;
                } else if self.open.confirm_leave {
                    self.open.confirm_leave = false;
                } else if self.open.panel.is_some() {
                    self.open.panel = None;
                } else if self.open.show_details {
                    if !self.open.close_in_details() {
                        self.open.show_details = false;
                    }
                } else if self.media.recording() {
                    self.cancel_recording(cx);
                } else if self.open.editing.is_some() {
                    self.cancel_editing(window, cx);
                } else if self.open.poll.is_some() {
                    self.open.poll = None;
                } else if self.open.location.is_some() {
                    self.open.location = None;
                } else if !self.open.attached.is_empty() {
                    self.open.attached.clear();
                } else if self.open.replying_to.is_some() {
                    self.open.replying_to = None;
                } else {
                    self.back(window, cx);
                }
            }
        }
        cx.notify();
    }

    /// Closes the page of rooms, back to the conversation it took the place
    /// of.
    pub(super) fn close_page(&mut self, cx: &mut Context<Self>) {
        let before = self.chat.update(cx, |chat, cx| chat.close_page(cx));
        if let Some(id) = before {
            self.open_conversation(id, cx);
        }
    }

    /// Lists the rooms of a space in the place of the conversation.
    pub(super) fn open_space_page(
        &mut self,
        space: caelum_core::ConversationId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.leave_timeline(window, cx);
        self.open = Default::default();
        self.chat
            .update(cx, |chat, cx| chat.browse_space(space, cx));
    }

    /// Where a conversation shows beside the list, one that opens ends the
    /// page of rooms it was opened from; on a phone, Back leads there.
    pub(super) fn follow_page(&mut self, window: &Window, cx: &mut Context<Self>) {
        let chat = self.chat.read(cx);
        let wide = crate::zoom::viewport_width(window) >= super::WIDE_LAYOUT;
        if wide && chat.active_conversation.is_some() && chat.page_open() {
            self.chat.update(cx, |chat, cx| {
                chat.close_page(cx);
            });
        }
    }

    /// Closes the open conversation, whatever of it shows.
    pub(super) fn close_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.leave_timeline(window, cx);
        self.open = Default::default();
        self.chat.update(cx, |chat, cx| chat.close_conversation(cx));
        cx.notify();
    }

    pub(super) fn back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let chat = self.chat.read(cx);
        if chat.thread.is_some() || chat.thread_list.is_some() {
            self.close_thread(window, cx);
            return;
        }
        self.open = Default::default();
        self.chat.update(cx, |chat, cx| chat.close_conversation(cx));
        self.messages.clear();
        cx.notify();
    }
}
