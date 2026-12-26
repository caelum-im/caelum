// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Opens parts of the app as if the user had, for the demo and screenshots.

use super::open::{Panel, SideTab};
use caelum_core::Protocol;
use gpui::{Bounds, Context, Pixels, Window};

use super::{CaelumApp, MenuKind, emoji};

impl CaelumApp {
    /// Opens a conversation as if the user clicked it.
    pub fn demo_open(&mut self, id: caelum_core::ConversationId, cx: &mut Context<Self>) {
        self.open_conversation(id, cx);
        let image = crate::demo::sample_image();
        self.chat
            .update(cx, |chat, cx| chat.demo_previews(&image, cx));
    }

    /// Shows what each thing in the design review room takes.
    pub fn demo_permissions(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.chat.update(cx, |chat, cx| {
            chat.open_room_form(cx);
            chat.demo_event(
                caelum_core::Protocol::Matrix,
                crate::demo::permissions(),
                cx,
            )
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
            self.open_conversation(caelum_core::ConversationId(address.into()), cx);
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

    /// Has the open chat in a call, with pictures if `pictures`.
    pub fn demo_call(&mut self, pictures: bool, cx: &mut Context<Self>) {
        self.chat
            .update(cx, |chat, cx| chat.demo_call(pictures, cx));
        let id = self.chat.read(cx).active_conversation.clone();
        if let Some(id) = id.filter(|_| pictures) {
            let frame = |width: u32, height: u32, tint: u8| crate::VideoFrame {
                width,
                height,
                bgra: (0..width * height)
                    .flat_map(|ix| {
                        let (x, y) = (ix % width, ix / width);
                        [
                            tint,
                            90 + (y * 90 / height) as u8,
                            60 + (x * 120 / width) as u8,
                            255,
                        ]
                    })
                    .collect(),
            };
            self.call.update(cx, |view, _| {
                view.demo(frame(640, 360, 150), frame(320, 180, 60), &id.0)
            });
        }
        cx.notify();
    }

    /// Has people of the open group in a call, with the user if `joined`.
    pub fn demo_group_call(&mut self, joined: bool, cx: &mut Context<Self>) {
        let Some(id) = self.chat.read(cx).active_conversation.clone() else {
            return;
        };
        let names = ["Ana", "Bruno Costa", "Chidi", "Dana"];
        self.chat.update(cx, |chat, cx| {
            let ongoing = caelum_core::CallEvent::Ongoing {
                conversation: id,
                names: names.map(ToOwned::to_owned).to_vec(),
            };
            chat.demo_call_device();
            chat.demo_event(Protocol::Matrix, ongoing.into(), cx);
            if !joined {
                return;
            }
            chat.demo_call(false, cx);
            let Some(call) = chat.calls.current.as_ref().map(|call| call.id.clone()) else {
                return;
            };
            let members = names.map(|name| caelum_core::CallMember {
                identities: vec![name.to_owned()],
                address: format!("@{}:example.org", name.to_lowercase()),
                name: name.to_owned(),
                avatar: None,
                own: false,
            });
            let members = members.to_vec();
            let members = caelum_core::CallEvent::Members { call, members };
            chat.demo_event(Protocol::Matrix, members.into(), cx);
        });
        cx.notify();
    }

    /// Has someone call.
    pub fn demo_ring(&mut self, video: bool, cx: &mut Context<Self>) {
        let Some(id) = self.chat.read(cx).active_conversation.clone() else {
            return;
        };
        self.chat.update(cx, |chat, cx| {
            chat.demo_call_device();
            let call = caelum_core::CallEvent::Incoming(caelum_core::IncomingCall {
                call: caelum_core::CallId("demo".into()),
                conversation: id,
                from: "Ana".into(),
                video,
                group: false,
                replaces: None,
            });
            chat.demo_event(Protocol::Matrix, call.into(), cx);
        });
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

    /// Shows who is in the open conversation.
    pub fn demo_members(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_side(SideTab::Members, window, cx);
    }

    /// Opens the menu of the call button, drawn at `at`.
    pub fn demo_call_menu(&mut self, at: Bounds<Pixels>, cx: &mut Context<Self>) {
        self.chat.update(cx, |chat, _| chat.demo_call_device());
        self.toggle_menu(MenuKind::Call, at, cx);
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

    /// Opens the active account's settings, at the page called `page` or as
    /// they open.
    pub fn demo_settings(
        &mut self,
        page: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(id) = self.chat.read(cx).active_account.clone() {
            self.settings.update(cx, |panel, cx| {
                panel.open(&id, window, cx);
                if let Some(page) = page {
                    panel.demo_page(page, cx);
                }
            });
        }
    }

    /// Opens the settings of the open room, at the page called `page` or as
    /// they open.
    pub fn demo_room_settings(
        &mut self,
        page: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_room_settings(window, cx);
        if let Some(page) = page {
            let pages = self.room_pages(cx);
            let entry = pages.iter().find(|entry| entry.label == page);
            let page = entry.unwrap_or_else(|| panic!("no page {page}")).page;
            self.show_room_page(Some(page), cx);
        }
    }

    /// Opens the menu with the ways to start a conversation, as if its
    /// button, drawn at `at`, were clicked.
    pub fn demo_new_chat_menu(&mut self, at: Bounds<Pixels>, cx: &mut Context<Self>) {
        self.toggle_menu(MenuKind::NewChat, at, cx);
    }

    /// Opens the menu of the conversation `id` in the list, as if its row
    /// were right clicked at `at`.
    pub fn demo_row_menu(
        &mut self,
        id: caelum_core::ConversationId,
        at: gpui::Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        self.open_row_menu(id, at, cx);
    }

    /// Shows what the app is.
    pub fn demo_about(&mut self, cx: &mut Context<Self>) {
        self.about.update(cx, |panel, cx| panel.open(cx));
    }

    /// Shows the third-party licenses, or that of the component `name`.
    pub fn demo_licenses(&mut self, name: Option<&str>, cx: &mut Context<Self>) {
        self.about
            .update(cx, |panel, cx| panel.demo_licenses(name, cx));
    }

    /// Replies to the shown message `id`.
    pub fn demo_reply(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(message) = self.messages.find(id).cloned() {
            self.reply_to(&message, window, cx);
        }
    }

    /// Opens the editor of a new poll.
    pub fn demo_poll(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.start_poll(window, cx);
    }

    /// Opens the editor to share a place.
    pub fn demo_location(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.start_location(window, cx);
    }

    /// Writes `@a` and has the server answer whom that may mean.
    pub fn demo_mention(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.composer.update(cx, |composer, cx| {
            composer.replace("@a", window, cx);
        });
        self.chat.update(cx, |chat, cx| {
            chat.demo_event(Protocol::Matrix, crate::demo::mention_matches(), cx)
        });
    }

    /// Lists the rooms of a space, as if its name were clicked.
    pub fn demo_space(
        &mut self,
        space: caelum_core::ConversationId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.chat
            .update(cx, |chat, cx| chat.select_space(Some(space.clone()), cx));
        self.open_space_page(space, window, cx);
    }

    /// Shows what can be changed about the browsed space.
    pub fn demo_space_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.start_space_edit(crate::state::SpaceEdit::Settings, window, cx);
    }

    /// Puts the rooms of the browsed space in order.
    pub fn demo_arrange(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.start_space_edit(crate::state::SpaceEdit::Order, window, cx);
    }

    /// Opens the dialog to create a group chat.
    pub fn demo_create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_add_box(super::add::AddBox::Create, window, cx);
    }

    /// Plays a voice message of a conversation that is not the open one.
    pub fn demo_playing(&mut self, cx: &mut Context<Self>) {
        self.play_elsewhere(cx);
    }

    /// Asks whether to leave the open room, in its details.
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
