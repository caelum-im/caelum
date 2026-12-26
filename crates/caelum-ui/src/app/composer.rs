// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Writing messages: the composer's text and drafts, replies, edits and
//! mentions.

use gpui::{
    AnyElement, Focusable as _, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, div,
};

use super::{BELOW_TIMELINE, emoji};
use crate::icons::{Icon, icon};
use crate::motion::{HoverFade, HoverFadeExt as _};
use crate::theme::space;
use crate::theme::{Palette, Type as _};
use crate::widgets::{
    Anchor, avatar, composer_field, icon_button_in, selectable_in_order, target_size,
};
use crate::zoom::px;

use caelum_core::{ConversationKind, Member, Message, MessageKind, MessageState, ReplyPreview};
use gpui::{Context, Window};

use super::{CaelumApp, MenuKind, TYPING_IDLE};
use crate::mention;

impl CaelumApp {
    pub(super) fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let body = self.composer.read(cx).value().trim().to_string();
        if body.is_empty() && (self.open.attached.is_empty() || self.open.editing.is_some()) {
            return;
        }
        if let Some(id) = self.open.editing.take() {
            let unchanged = self
                .messages
                .shown
                .iter()
                .any(|m| m.id == id && m.source() == body);
            if !unchanged {
                self.chat.update(cx, |chat, _| chat.edit_message(id, body));
            }
            self.chat.update(cx, |chat, _| chat.set_typing(false));
            let draft = self.editing_draft.take().unwrap_or_default();
            self.set_composer(draft, window, cx);
            self.open.mention_at = None;
            self.open.mentions.clear();
            cx.notify();
            return;
        }
        let mentions = mention::still_mentioned(&body, &std::mem::take(&mut self.open.mentions));
        self.open.mention_at = None;
        if self.open.attached.is_empty() {
            let reply_to = self.open.replying_to.take().map(|(id, _)| id);
            self.chat
                .update(cx, |chat, _| chat.send_text(body, reply_to, mentions));
        } else {
            self.send_attached(body, mentions, cx);
        }
        self.composer
            .update(cx, |s, cx| s.set_value("", window, cx));
        if let Some(key) = self.composer_target.clone() {
            self.chat.update(cx, |chat, _| chat.set_draft(key, ""));
        }
        self.messages.jump_to_end();
    }

    /// Whether the composer has focus and, where there is an on-screen
    /// keyboard, that is open too. Focus alone would open it again.
    fn typing_in_composer(&self, window: &Window, cx: &gpui::App) -> bool {
        let keyboard = self.hooks.keyboard_height.is_none() || self.hooks.keyboard_height() > 0.;
        keyboard && self.composer.read(cx).focus_handle(cx).is_focused(window)
    }

    /// Puts `text` in the composer, with the cursor after it.
    pub(super) fn set_composer(
        &mut self,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let end = text.len();
        self.composer.update(cx, |s, cx| {
            s.set_value(text, window, cx);
            s.set_selected_range(end..end, cx);
        });
    }

    /// The text the composer holds for its conversation: while an own
    /// message is edited, what it held before.
    pub(super) fn written(&self, cx: &gpui::App) -> String {
        match &self.editing_draft {
            Some(draft) => draft.clone(),
            None => self.composer.read(cx).value().to_string(),
        }
    }

    /// Keeps the composer's text as the draft of its conversation.
    pub(super) fn save_draft(&mut self, cx: &mut Context<Self>) {
        if let Some(key) = self.composer_target.clone() {
            let written = self.written(cx);
            self.chat
                .update(cx, |chat, _| chat.set_draft(key, &written));
        }
    }

    /// Once another conversation or thread is open, keeps what was written
    /// in the one before and brings back what was written in this one.
    pub(super) fn follow_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let target = self.chat.read(cx).draft_key();
        if target == self.composer_target {
            return;
        }
        self.cancel_recording(cx);
        self.save_draft(cx);
        self.open.editing = None;
        self.open.attached.clear();
        self.open.poll = None;
        self.open.location = None;
        self.editing_draft = None;
        self.open.mention_at = None;
        self.open.mentions.clear();
        let restored = target
            .as_ref()
            .and_then(|key| self.chat.read(cx).draft(key))
            .unwrap_or_default()
            .to_owned();
        self.composer_target = target;
        self.set_composer(restored, window, cx);
        // The empty composer says where the message goes.
        let hint = {
            let chat = self.chat.read(cx);
            let name = chat
                .active()
                .zip(chat.active_conversation.as_ref())
                .and_then(|(account, id)| account.conversations.get(id))
                .map(|c| c.name.clone());
            match (chat.thread.is_some(), name) {
                (true, _) => "Reply in the thread".to_owned(),
                (false, Some(name)) if !name.is_empty() => format!("Message {name}"),
                _ => "Message".to_owned(),
            }
        };
        self.composer
            .update(cx, |s, cx| s.set_placeholder(hint, window, cx));
        // Here, as a notification opens a conversation without a click in
        // the list, and so does joining a room.
        self.load_members(cx);
        self.fill_details(window, cx);
        cx.notify();
    }

    /// Puts an own message's text in the composer to correct it.
    pub(super) fn start_editing(
        &mut self,
        message: &Message,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open.replying_to = None;
        self.open.poll = None;
        self.open.location = None;
        if self.editing_draft.is_none() {
            self.editing_draft = Some(self.composer.read(cx).value().to_string());
        }
        self.open.editing = Some(message.id.clone());
        // An action keeps its command, so it stays one.
        let body = match message.kind {
            MessageKind::Emote => format!("/me {}", message.source()),
            _ => message.source(),
        };
        self.composer
            .update(cx, |s, cx| s.set_value(body, window, cx));
        self.close_message_menu(cx);
        self.composer.update(cx, |s, cx| s.focus(window, cx));
    }

    pub(super) fn cancel_editing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.open.editing.take().is_some() {
            let draft = self.editing_draft.take().unwrap_or_default();
            self.set_composer(draft, window, cx);
        }
        cx.notify();
    }

    /// Reports typing while the composer has text, until a pause, and in
    /// group chats looks up the members an "@name" may mean.
    pub(super) fn composer_changed(&mut self, cx: &mut Context<Self>) {
        let (text, cursor) = {
            let composer = self.composer.read(cx);
            (composer.value().to_string(), composer.cursor())
        };
        let chat = self.chat.read(cx);
        let group = chat
            .active()
            .zip(chat.active_conversation.as_ref())
            .and_then(|(account, id)| account.conversations.get(id))
            .is_some_and(|c| c.kind == ConversationKind::Group);
        let found = if group {
            mention::query_at(&text, cursor)
        } else {
            None
        };
        if let Some((_, query)) = &found
            && self.open.mention_at.as_ref().map(|(_, q)| q) != Some(query)
        {
            let query = query.clone();
            self.chat.update(cx, |chat, _| chat.find_members(query));
        }
        self.open.mention_at = found;
        cx.notify();
        let typing = !text.trim().is_empty();
        self.chat.update(cx, |chat, _| chat.set_typing(typing));
        self.open.typing_idle = typing.then(|| {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(TYPING_IDLE).await;
                let _ = this.update(cx, |this, cx| {
                    this.chat.update(cx, |chat, _| chat.set_typing(false));
                });
            })
        });
    }

    /// The members found for the "@name" being typed.
    pub(super) fn mention_choices(&self, cx: &gpui::App) -> Vec<Member> {
        self.open
            .mention_at
            .as_ref()
            .map(|(_, query)| self.chat.read(cx).member_matches(query).to_vec())
            .unwrap_or_default()
    }

    /// Puts `member`'s name in place of the "@name" being typed, to
    /// mention them when the message is sent.
    pub(super) fn pick_mention(
        &mut self,
        member: Member,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((range, _)) = self.open.mention_at.take() else {
            return;
        };
        let name = format!("{} ", member.name);
        self.composer.update(cx, |composer, cx| {
            composer.set_selected_range(range, cx);
            composer.replace(name, window, cx);
            composer.focus(window, cx);
        });
        if !self.open.mentions.iter().any(|m| m.id == member.id) {
            self.open.mentions.push(member);
        }
        cx.notify();
    }

    pub(super) fn reply_to(
        &mut self,
        message: &Message,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.open.editing.is_some() {
            self.cancel_editing(window, cx);
        }
        self.open.replying_to = Some((
            message.id.clone(),
            ReplyPreview {
                sender_name: message.sender_name.clone(),
                body: message.preview(),
            },
        ));
        self.close_message_menu(cx);
        self.composer.update(cx, |s, cx| s.focus(window, cx));
    }

    /// The last message the user sent that can still be edited, for Up in
    /// an empty composer.
    pub(super) fn last_editable(&self, cx: &gpui::App) -> Option<Message> {
        let edits = self
            .chat
            .read(cx)
            .active()
            .is_some_and(|a| a.protocol.features().edits);
        if !edits {
            return None;
        }
        self.messages
            .shown
            .iter()
            .rev()
            .find(|m| {
                m.own
                    && matches!(m.kind, MessageKind::Text | MessageKind::Emote)
                    && m.attachment.is_none()
                    && m.poll.is_none()
                    && m.place().is_none()
                    && m.state != MessageState::Sending
            })
            .cloned()
    }

    /// The box messages are written in, with what is being replied to or
    /// edited above the text.
    pub(super) fn render_composer(
        &self,
        palette: &Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let keyboard = self.hooks.keyboard_height();
        let focused = self.composer.read(cx).focus_handle(cx).is_focused(window);
        if let Some(poll) = &self.open.poll {
            return div()
                .flex_none()
                .px_4()
                .pt_1()
                .pb(px(16. + keyboard))
                .child(self.render_poll_editor(poll, palette, window, cx));
        }
        if let Some(draft) = &self.open.location {
            return div()
                .flex_none()
                .px_4()
                .pt_1()
                .pb(px(16. + keyboard))
                .child(self.render_location_editor(draft, palette, window, cx));
        }
        let input_row = if self.media.recording() {
            self.render_recording(palette, cx)
        } else {
            self.render_input_row(palette, window, cx)
        };
        div()
            .flex()
            .flex_col()
            .gap_2()
            .flex_none()
            .px_4()
            .pt_1()
            .pb(px(16. + keyboard))
            .children(self.render_mentions(palette, cx))
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_col()
                    // The handles of selected text hang out below: nothing
                    // clips them, and the outline, which GPUI would paint
                    // over what is inside, is behind them.
                    .border_1()
                    .child(
                        div()
                            .absolute()
                            .inset(gpui::px(-1.))
                            .rounded(px(10.))
                            .border_1()
                            .border_color(if focused {
                                palette.border_strong
                            } else {
                                palette.border
                            })
                            .bg(palette.field),
                    )
                    .children(self.render_reply_strip(palette, cx))
                    .children(self.render_edit_strip(palette, cx))
                    .children(self.render_attached(palette, cx))
                    .child(input_row),
            )
    }

    fn render_input_row(
        &self,
        palette: &Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let editable_last = self.last_editable(cx);
        let anchor = Anchor::default();
        div()
            .flex()
            .items_end()
            .gap_1()
            .px_1()
            .py(px(4.))
            // A press beside the text is meant for it. The field and the
            // buttons take their own.
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    if !window.default_prevented() {
                        this.composer.update(cx, |s, cx| s.focus(window, cx));
                        window.prevent_default();
                    }
                }),
            )
            .child(div().relative().child(anchor.mark()).child(icon_button_in(
                "attach",
                Icon::CirclePlus,
                20.,
                palette.muted_foreground,
                "Attach",
                palette,
                cx.listener(move |this, _, _, cx| {
                    // Where the button is once the keyboard is gone, which
                    // this press closes: the menu follows it there.
                    let mut at = anchor.bounds();
                    at.origin.y += px(this.hooks.keyboard_height());
                    this.toggle_menu(MenuKind::Attach, at, cx)
                }),
            )))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    // As tall as the buttons beside it, so one line
                    // of text centers on their icons.
                    .min_h(target_size(32.))
                    .items_center()
                    // A file or picture on the clipboard is attached
                    // rather than pasted as text.
                    .capture_action(cx.listener(|this, _: &gpui_base::input::Paste, _, cx| {
                        if this.paste_attachment(cx) {
                            cx.stop_propagation();
                        }
                    }))
                    // Up in an empty composer edits the last
                    // message the user sent.
                    .capture_key_down(cx.listener(
                        move |this, event: &gpui::KeyDownEvent, window, cx| {
                            let k = &event.keystroke;
                            if k.key == "up"
                                && !k.modifiers.modified()
                                && this.open.editing.is_none()
                                && this.composer.read(cx).value().is_empty()
                                && let Some(message) = editable_last.clone()
                            {
                                this.start_editing(&message, window, cx);
                                cx.stop_propagation();
                            }
                        },
                    ))
                    .child(composer_field(&self.composer, palette, window, cx)),
            )
            .child(icon_button_in(
                "composer-emoji",
                Icon::FaceSlightlySmiling,
                20.,
                palette.muted_foreground,
                "Emoji",
                palette,
                cx.listener(|this, _, window, cx| {
                    this.toggle_emoji(emoji::EmojiTarget::Composer, window, cx)
                }),
            ))
            // The press gives the button focus, which would close the
            // on-screen keyboard.
            .child(
                div()
                    .capture_any_mouse_down(cx.listener(|this, _, window, cx| {
                        this.open.sending_from_field = this.typing_in_composer(window, cx);
                    }))
                    .child(self.render_send(palette, cx)),
            )
            .into_any_element()
    }

    /// The button at the end of the composer. With nothing typed, it records
    /// a voice message instead.
    fn render_send(&self, palette: &Palette, cx: &Context<Self>) -> HoverFade<gpui_base::Button> {
        let written = !self.composer.read(cx).value().trim().is_empty()
            || (!self.open.attached.is_empty() && self.open.editing.is_none());
        let voice = self.hooks.audio.is_some() && self.open.editing.is_none() && !written;
        if voice {
            icon_button_in(
                "record",
                Icon::Mic,
                20.,
                palette.muted_foreground,
                "Record a voice message",
                palette,
                cx.listener(|this, _, _, cx| this.start_recording(cx)),
            )
        } else if written {
            icon_button_in(
                "send",
                Icon::SendHorizontal,
                18.,
                palette.primary_foreground,
                "Send",
                palette,
                cx.listener(|this, _, window, cx| {
                    this.send(window, cx);
                    if std::mem::take(&mut this.open.sending_from_field) {
                        this.composer.update(cx, |s, cx| s.focus(window, cx));
                    }
                }),
            )
            .colors(palette.primary, palette.primary_hover)
            .press(palette.primary_pressed)
        } else {
            // Nothing to send yet: the button rests.
            icon_button_in(
                "send",
                Icon::SendHorizontal,
                18.,
                palette.disabled,
                "Write a message to send",
                palette,
                |_, _, _| {},
            )
            .cursor_default()
            .disabled(true)
        }
    }

    /// The members that fit the "@name" being typed.
    fn render_mentions(&self, palette: &Palette, cx: &Context<Self>) -> Option<gpui::Div> {
        let choices = self.mention_choices(cx);
        if choices.is_empty() {
            return None;
        }
        let list = div()
            .flex()
            .flex_col()
            .children(choices.into_iter().enumerate().map(|(ix, member)| {
                // An XMPP occupant's address is just the room and nickname.
                let address = match member.is_everyone() {
                    true => Some("Everyone here".to_owned()),
                    false => (!member.id.ends_with(&format!("/{}", member.name)))
                        .then(|| member.id.clone()),
                };
                div()
                    .id(("mention", ix))
                    .debug_selector(|| format!("mention-{ix}"))
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_2()
                    .py(px(6.))
                    .min_h(target_size(space::FIELD))
                    .rounded(px(6.))
                    .cursor_pointer()
                    .hover_fade(gpui::transparent_black(), palette.fill_hover)
                    .child(avatar(&member.id, &member.name, 24., palette))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .min_w_0()
                            .child(
                                div()
                                    .truncate()
                                    .t_name()
                                    .text_color(palette.foreground)
                                    .child(member.name.clone()),
                            )
                            .children(address.map(|address| {
                                div()
                                    .truncate()
                                    .t_meta()
                                    .text_color(palette.muted_foreground)
                                    .child(address)
                            })),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.pick_mention(member.clone(), window, cx)
                    }))
            }));
        Some(
            div()
                .p_1()
                .rounded(px(10.))
                .border_1()
                .border_color(palette.border)
                .bg(palette.elevated)
                .shadow(palette.popover_shadow())
                .child(list),
        )
    }

    fn render_reply_strip(&self, palette: &Palette, cx: &Context<Self>) -> Option<gpui::Div> {
        self.open.replying_to.as_ref().map(|(_, preview)| {
            composer_strip(
                Icon::Reply,
                Some(format!("Replying to {}", preview.sender_name)),
                Some(
                    selectable_in_order("reply-preview", preview.body.clone(), BELOW_TIMELINE)
                        .min_w_0()
                        .truncate()
                        .text_color(palette.faint)
                        .into_any_element(),
                ),
                icon_button_in(
                    "cancel-reply",
                    Icon::X,
                    16.,
                    palette.muted_foreground,
                    "Cancel reply",
                    palette,
                    cx.listener(|this, _, _, cx| {
                        this.open.replying_to = None;
                        cx.notify();
                    }),
                ),
                palette,
            )
        })
    }

    /// The files that go with the message, each with a way to leave it out.
    fn render_attached(
        &self,
        palette: &Palette,
        cx: &Context<Self>,
    ) -> Option<gpui::Stateful<gpui::Div>> {
        if self.open.attached.is_empty() || self.open.editing.is_some() {
            return None;
        }
        let files = self.open.attached.iter().enumerate().map(|(ix, path)| {
            let name = path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            let kind = match caelum_core::AttachmentKind::of_path(path) {
                caelum_core::AttachmentKind::Image => Icon::Image,
                _ => Icon::File,
            };
            composer_strip(
                kind,
                None,
                Some(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_color(palette.foreground)
                        .child(name)
                        .into_any_element(),
                ),
                icon_button_in(
                    ("detach", ix),
                    Icon::X,
                    16.,
                    palette.muted_foreground,
                    "Remove file",
                    palette,
                    cx.listener(move |this, _, _, cx| {
                        if ix < this.open.attached.len() {
                            this.open.attached.remove(ix);
                        }
                        cx.notify();
                    }),
                ),
                palette,
            )
        });
        Some(
            div()
                .id("attached")
                .flex()
                .flex_col()
                .flex_none()
                .max_h(px(160.))
                .overflow_y_scroll()
                .children(files),
        )
    }

    fn render_edit_strip(&self, palette: &Palette, cx: &Context<Self>) -> Option<gpui::Div> {
        self.open.editing.as_ref().map(|_| {
            composer_strip(
                Icon::Pencil,
                Some("Editing your message".to_owned()),
                None,
                icon_button_in(
                    "cancel-edit",
                    Icon::X,
                    16.,
                    palette.muted_foreground,
                    "Cancel editing",
                    palette,
                    cx.listener(|this, _, window, cx| this.cancel_editing(window, cx)),
                ),
                palette,
            )
        })
    }
}

/// A line over the composer's text, about what the message being written is.
fn composer_strip(
    glyph: Icon,
    label: Option<String>,
    detail: Option<AnyElement>,
    close: HoverFade<gpui_base::Button>,
    palette: &Palette,
) -> gpui::Div {
    div()
        .flex()
        .items_center()
        // The composer's columns: its first button, the text and
        // its last button.
        .gap_1()
        .px_1()
        .h(target_size(36.))
        .border_b_1()
        .border_color(palette.border)
        .child(
            div()
                .flex()
                .flex_none()
                .justify_center()
                .w(target_size(32.))
                .child(icon(glyph, 14., palette.muted_foreground)),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .flex_1()
                .min_w_0()
                .t_small()
                .children(label.map(|label| {
                    div()
                        .flex_none()
                        .text_color(palette.muted_foreground)
                        .child(label)
                }))
                .children(detail),
        )
        .child(close)
}
