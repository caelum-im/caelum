//! Opens parts of the app as if the user had, for the demo and screenshots.

use super::open::Panel;
use anemo_core::Protocol;
use gpui::{Bounds, Context, Pixels, Window};

use super::{AnemoApp, MenuKind, emoji};

impl AnemoApp {
    /// Opens a conversation as if the user clicked it.
    pub fn demo_open(&mut self, id: anemo_core::ConversationId, cx: &mut Context<Self>) {
        self.open_conversation(id, cx);
        let image = crate::demo::sample_image();
        self.chat
            .update(cx, |chat, cx| chat.demo_previews(&image, cx));
    }

    /// Shows what each thing in the design review room takes.
    pub fn demo_permissions(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.chat.update(cx, |chat, cx| {
            chat.open_room_form(cx);
            chat.demo_event(anemo_core::Protocol::Matrix, crate::demo::permissions(), cx)
        });
        self.follow_room_form(window, cx);
    }

    /// Opens an XMPP demo conversation, optionally showing encryption details.
    pub fn demo_xmpp(&mut self, address: &str, encryption: bool, cx: &mut Context<Self>) {
        let account = self
            .chat
            .read(cx)
            .accounts
            .iter()
            .find(|a| a.protocol == Protocol::Xmpp)
            .map(|a| a.id.clone());
        if let Some(account) = account {
            self.chat
                .update(cx, |chat, cx| chat.select_account(account, cx));
            self.open_conversation(anemo_core::ConversationId(address.into()), cx);
            self.open.panel = encryption.then_some(Panel::Security);
        }
    }

    /// Opens the account menu as if its button, drawn at `at`, were clicked.
    pub fn demo_account_menu(&mut self, at: Bounds<Pixels>, cx: &mut Context<Self>) {
        self.toggle_menu(MenuKind::Account, at, cx);
    }

    /// Shows the camera's picture while it looks for a QR code.
    pub fn demo_camera(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (width, height) = (640, 360);
        let bgra = (0..width * height)
            .flat_map(|ix| {
                let (x, y) = (ix % width, ix / width);
                [120 + (y / 4) as u8, 110, 60 + (x / 5) as u8, 255]
            })
            .collect();
        self.camera_shows(crate::CameraShows::Starting, window, cx);
        let frame = crate::VideoFrame {
            width,
            height,
            bgra,
        };
        self.camera_shows(crate::CameraShows::Picture(frame), window, cx);
    }

    /// Shows the emoji picker for the composer.
    pub fn demo_emoji(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_emoji(emoji::EmojiTarget::Composer, window, cx);
    }

    /// Shows the sticker packs of the XMPP account over the open chat.
    pub fn demo_stickers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.demo_emoji(window, cx);
        let image = crate::demo::sample_image();
        self.chat
            .update(cx, |chat, cx| chat.demo_stickers(&image, cx));
        self.toggle_stickers(window, cx);
    }

    /// Opens the second of those packs, to change it.
    pub fn demo_pack_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let packs = self.picker.packs.clone();
        self.edit_pack(packs.get(1), window, cx);
    }

    /// Searches the open conversation for `query`, as if the user typed it.
    pub fn demo_search(&mut self, query: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.open_search(window, cx);
        self.fields.search.update(cx, |input, cx| {
            input.set_value(query.to_owned(), window, cx)
        });
        self.submit_search(cx);
    }

    /// Opens the details of the open conversation.
    pub fn demo_details(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_details(window, cx);
    }

    /// Opens the open conversation's menu, as if its button, drawn at `at`,
    /// were clicked.
    pub fn demo_room_menu(&mut self, at: Bounds<Pixels>, cx: &mut Context<Self>) {
        self.toggle_menu(MenuKind::Room, at, cx);
    }

    /// Opens the menu of the shown message `id`, as if it were right
    /// clicked at `at`.
    pub fn demo_message_menu(&mut self, id: &str, at: gpui::Point<Pixels>, cx: &mut Context<Self>) {
        self.open_message_menu(id.to_owned(), at, cx);
    }

    /// Shows the picture of the shown message `id` over the window, as if
    /// it were tapped.
    pub fn demo_view(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(message) = self.messages.find(id).cloned() {
            self.view_media(&message, window, cx);
        }
    }

    /// Opens the conversation switcher.
    pub fn demo_switcher(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_switcher(window, cx);
    }

    /// Opens the active account's settings.
    pub fn demo_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.chat.read(cx).active_account.clone() {
            self.settings
                .update(cx, |panel, cx| panel.open(&id, window, cx));
        }
    }

    /// Replies to the shown message `id`.
    pub fn demo_reply(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(message) = self.messages.find(id).cloned() {
            self.reply_to(&message, window, cx);
        }
    }

    /// Asks whether to leave the open room.
    pub fn demo_leave(&mut self, cx: &mut Context<Self>) {
        self.ask_to_leave();
        cx.notify();
    }

    /// Opens the "verify this device" dialog for the active account.
    pub fn demo_verify(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.chat.read(cx).active_account.clone() {
            self.security
                .update(cx, |panel, cx| panel.demo_open(id, cx));
        }
    }
}
