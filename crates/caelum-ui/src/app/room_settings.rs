// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! The settings of a group chat, in a dialog of their own: what those who
//! look after it change, apart from what everyone looks up in its details.

use std::rc::Rc;

use caelum_core::{
    Conversation, ConversationDetails, ConversationId, ConversationKind, HistoryVisibility,
    JoinRule, RoomSettings,
};
use gpui::{
    AnyElement, Context, FontWeight, ParentElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _,
};

use super::rooms::{Confirm, confirm_box, field_row};
use super::{CaelumApp, Detail, WIDE_LAYOUT, action_chip, choice_chip};
use crate::icons::{Icon, icon};
use crate::layout::{Edge as _, chip_row, form_row};
use crate::pages::{Entry, Group, Pages, section};
use crate::theme::{Palette, Type as _};
use crate::widgets::{ButtonKind, avatar_or_image, button, radio_list, radio_row, selectable};
use crate::words::words;

/// What of the room they are about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RoomPage {
    /// Its name, topic and picture.
    General,
    Addresses,
    /// Who may join, read and do what.
    Access,
    /// What is changed once, if ever.
    Advanced,
}

/// The pages there is something on for a conversation. Where `all` cannot be
/// set here (XMPP), a form of the server's has the rest.
fn pages_of(
    conversation: &Conversation,
    details: &ConversationDetails,
    all: bool,
) -> Vec<Entry<RoomPage>> {
    let group = conversation.kind == ConversationKind::Group;
    let changes = details.can_rename
        || details.can_set_topic
        || details.can_set_avatar
        || details.can_configure
        || details.can_destroy;
    let entry = |page, label, glyph| Entry { page, label, glyph };
    let mut pages = Vec::new();
    if group && (changes || all) {
        pages.push(entry(RoomPage::General, "General", Icon::Settings2));
    }
    if let Some(room) = details.room.as_ref().filter(|_| all) {
        if group {
            pages.push(entry(RoomPage::Addresses, "Addresses", Icon::Hash));
        }
        pages.push(entry(RoomPage::Access, "Access", Icon::KeyRound));
        if group || room.can_encrypt {
            pages.push(entry(
                RoomPage::Advanced,
                "Advanced",
                Icon::SlidersHorizontal,
            ));
        }
    }
    pages
}

impl CaelumApp {
    /// What the open conversation's settings are called, if it has any.
    pub(super) fn room_settings_label(&self, cx: &gpui::App) -> Option<String> {
        let chat = self.chat.read(cx);
        let account = chat.active()?;
        let conversation = account
            .conversations
            .get(chat.active_conversation.as_ref()?)?;
        if conversation.pending() || self.room_pages(cx).is_empty() {
            return None;
        }
        Some(match conversation.kind {
            ConversationKind::Group => format!("{} settings", words(account.protocol).capital),
            ConversationKind::Direct => "Chat settings".to_owned(),
        })
    }

    pub(super) fn room_pages(&self, cx: &gpui::App) -> Vec<Entry<RoomPage>> {
        let chat = self.chat.read(cx);
        let open = chat
            .active()
            .zip(chat.active_conversation.as_ref())
            .and_then(|(account, id)| account.conversations.get(id))
            .zip(chat.open_details());
        let all = chat.capabilities().room_settings;
        open.map(|(conversation, details)| pages_of(conversation, details, all))
            .unwrap_or_default()
    }

    pub(super) fn open_room_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.fill_details(window, cx);
        self.open.confirm = None;
        self.open.restricting = None;
        self.open.show_settings = true;
        self.show_room_page(None, cx);
    }

    /// Goes to a page of the settings, or on a phone to the list of them.
    pub(super) fn show_room_page(&mut self, page: Option<RoomPage>, cx: &mut Context<Self>) {
        self.open.settings_page = page;
        self.open.confirm = None;
        self.settings_keep = Default::default();
        cx.notify();
    }

    pub(super) fn close_room_settings(&mut self, cx: &mut Context<Self>) {
        self.open.show_settings = false;
        self.open.confirm = None;
        self.open.restricting = None;
        cx.notify();
    }

    /// One step back in the settings: out of a question, on a phone from a
    /// page to the list of them, else closed.
    pub(super) fn room_settings_back(&mut self, window: &Window, cx: &mut Context<Self>) {
        let narrow = crate::zoom::viewport_width(window) < WIDE_LAYOUT;
        let alone = self.room_pages(cx).len() == 1;
        if self.open.confirm.take().is_some() {
            cx.notify();
        } else if narrow && !alone && self.open.settings_page.is_some() {
            self.show_room_page(None, cx);
        } else {
            self.close_room_settings(cx);
        }
    }

    /// The dialog, while it is open. `opened` runs from 0 to 1 as it opens.
    pub(super) fn render_room_settings(
        &self,
        opened: f32,
        palette: &Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let title = self.room_settings_label(cx)?;
        let chat = self.chat.read(cx);
        let account = chat.active()?;
        let conversation = account
            .conversations
            .get(chat.active_conversation.as_ref()?)?;
        let details = chat.open_details()?;
        let this = cx.entity();
        let pick = this.clone();
        let pages = Pages {
            id: "room-settings",
            title: title.into(),
            groups: vec![Group {
                label: Some(conversation.name.clone().into()),
                entries: self.room_pages(cx),
            }],
            chosen: self.open.settings_page,
            narrow: crate::zoom::viewport_width(window) < WIDE_LAYOUT,
            pick: Rc::new(move |page, _, cx| {
                pick.update(cx, |this, cx| this.show_room_page(page, cx));
            }),
            close: Rc::new(move |_, cx| {
                this.update(cx, |this, cx| this.close_room_settings(cx));
            }),
        };
        let content = |page| match (page, &details.room) {
            (RoomPage::General, _) => {
                self.render_general(conversation, details, palette, window, cx)
            }
            (_, None) => Vec::new(),
            (RoomPage::Addresses, Some(room)) => {
                vec![self.render_addresses(room, account.server(), palette, window, cx)]
            }
            (RoomPage::Access, Some(room)) => {
                let group = conversation.kind == ConversationKind::Group;
                let mut sections = Vec::new();
                if group {
                    sections.push(self.render_join_rule(room, palette, cx));
                }
                sections.push(self.render_history(room, palette, cx));
                if details.can_configure {
                    sections.push(self.render_permissions(palette, cx));
                }
                sections
            }
            (RoomPage::Advanced, Some(room)) => {
                let group = conversation.kind == ConversationKind::Group;
                let mut sections = Vec::new();
                if room.can_encrypt {
                    sections.push(self.render_turn_on_encryption(palette, cx));
                }
                if group {
                    sections.push(self.render_room_version(room, palette, cx));
                }
                sections
            }
        };
        Some(pages.render(&self.hooks, &self.settings_keep, opened, palette, content))
    }

    /// Its name, topic and picture and, where its server has more to set in
    /// a form, the way there; and closing it for good.
    fn render_general(
        &self,
        conversation: &Conversation,
        details: &ConversationDetails,
        palette: &Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> Vec<gpui::Div> {
        let word = match self.chat.read(cx).active() {
            Some(account) => words(account.protocol),
            None => return Vec::new(),
        };
        let mut about = section("Name and topic", palette);
        if !details.can_rename && !details.can_set_topic && !details.can_set_avatar {
            about = about.child(div().t_small().text_color(palette.muted_foreground).child(
                format!(
                    "Only the {}'s owners and moderators can change its name, topic and picture.",
                    word.room
                ),
            ));
        }
        if details.can_set_avatar {
            about = about.child(self.render_room_picture(conversation, palette, cx));
        }
        if details.can_rename {
            about = about.child(field_row(
                "rename",
                "Name",
                &self.fields.rename,
                "Rename",
                palette,
                window,
                cx,
                |this, window, cx| this.submit_detail(Detail::Name, window, cx),
            ));
        }
        if details.can_set_topic {
            about = about.child(field_row(
                "topic",
                "Topic",
                &self.fields.topic,
                "Set",
                palette,
                window,
                cx,
                |this, window, cx| this.submit_detail(Detail::Topic, window, cx),
            ));
        }
        let mut sections = vec![about];
        // Matrix has it with who may do what.
        if details.can_configure && !self.chat.read(cx).capabilities().room_settings {
            sections.push(
                section("More settings", palette).child(self.render_form_link(
                    "The other settings your server has for it, such as who may join.",
                    palette,
                    cx,
                )),
            );
        }
        if details.can_destroy {
            sections.push(self.render_destroy(word.room, palette, cx));
        }
        sections
    }

    /// The room's picture, with buttons to change or remove it.
    fn render_room_picture(
        &self,
        conversation: &Conversation,
        palette: &Palette,
        cx: &Context<Self>,
    ) -> gpui::Div {
        let account = self.chat.read(cx).active();
        let image = account.and_then(|a| a.avatar_image(conversation.avatar.as_deref()));
        let has = conversation.avatar.is_some();
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(avatar_or_image(
                image,
                &conversation.id.0,
                &conversation.name,
                48.,
                palette,
            ))
            .child(button(
                "info-picture",
                if has {
                    "Change picture"
                } else {
                    "Choose a picture"
                },
                ButtonKind::Secondary,
                palette,
                cx.listener(|this, _, _, cx| this.pick_room_picture(cx)),
            ))
            .when(has, |d| {
                d.child(button(
                    "info-picture-remove",
                    "Remove",
                    ButtonKind::Secondary,
                    palette,
                    cx.listener(|this, _, _, cx| {
                        this.command(cx, |conversation| caelum_core::RoomCommand::SetRoomAvatar {
                            conversation,
                            path: None,
                        })
                    }),
                ))
            })
    }

    /// Who may do what, which a form of its own has.
    fn render_permissions(&self, palette: &Palette, cx: &Context<Self>) -> gpui::Div {
        section("Permissions", palette).child(self.render_form_link(
            "Who may write, invite, pin and change the room, and which servers take part.",
            palette,
            cx,
        ))
    }

    /// Says what the server's form is about, with a button that opens it.
    fn render_form_link(
        &self,
        about: &'static str,
        palette: &Palette,
        cx: &Context<Self>,
    ) -> gpui::Div {
        form_row()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .t_small()
                    .text_color(palette.foreground)
                    .child(about),
            )
            .child(button(
                "info-room-form",
                "Open",
                ButtonKind::Outline,
                palette,
                cx.listener(|this, _, _, cx| {
                    this.chat.update(cx, |chat, cx| chat.open_room_form(cx));
                }),
            ))
    }

    /// Closing the room for everyone, which asks first.
    fn render_destroy(
        &self,
        word: &'static str,
        palette: &Palette,
        cx: &Context<Self>,
    ) -> gpui::Div {
        let part = section(format!("Close the {word}"), palette);
        if self.open.confirm == Some(Confirm::Destroy) {
            return part.child(confirm_box(
                "Close it for good? Everyone is sent away, and its messages are deleted from \
                 the server. This cannot be undone.",
                "Close for everyone",
                true,
                palette,
                cx,
                |this, cx| {
                    this.close_room_settings(cx);
                    this.open.show_details = false;
                    this.command(cx, caelum_core::RoomCommand::DestroyRoom);
                },
            ));
        }
        part.child(
            div()
                .t_small()
                .text_color(palette.muted_foreground)
                .child("Everyone is sent away, and its messages are deleted from the server."),
        )
        .child(div().flex().child(button(
            "info-destroy",
            "Close for everyone…",
            ButtonKind::Danger,
            palette,
            cx.listener(|this, _, _, cx| {
                this.open.confirm = Some(Confirm::Destroy);
                cx.notify();
            }),
        )))
    }

    /// The room's addresses, and the server's directory.
    fn render_addresses(
        &self,
        settings: &RoomSettings,
        own_server: &str,
        palette: &Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> gpui::Div {
        let muted = palette.muted_foreground;
        let mut addresses = section("Where people find it", palette);
        let all: Vec<(String, bool)> = settings
            .main_alias
            .iter()
            .map(|a| (a.clone(), true))
            .chain(settings.alt_aliases.iter().map(|a| (a.clone(), false)))
            .collect();
        if all.is_empty() {
            addresses = addresses.child(
                div()
                    .t_small()
                    .text_color(muted)
                    .child("It has no address: people join it by invitation or by its ID."),
            );
        }
        for (alias, main) in all {
            let can = settings.can_change_aliases;
            let (make_main, remove) = (alias.clone(), alias.clone());
            addresses = addresses.child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        selectable(
                            gpui::ElementId::Name(format!("alias-{alias}").into()),
                            alias.clone(),
                        )
                        .flex_1()
                        .min_w_0()
                        .t_small()
                        .text_color(palette.foreground)
                        .when(main, |d| d.font_weight(FontWeight::MEDIUM)),
                    )
                    .when(main, |d| {
                        d.child(div().t_meta().text_color(muted).child("Main address"))
                    })
                    .when(can && !main, |d| {
                        d.child(
                            action_chip(format!("alias-main-{alias}"), "Make main", None, palette)
                                // Its words end where "Main address" does.
                                .chip_words_at_end()
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let alias = make_main.clone();
                                    this.command(cx, |conversation| {
                                        caelum_core::RoomCommand::SetMainAlias {
                                            conversation,
                                            alias,
                                        }
                                    })
                                })),
                        )
                    })
                    .when(can, |d| {
                        d.child(
                            crate::widgets::icon_button_in(
                                gpui::ElementId::Name(format!("alias-remove-{alias}").into()),
                                Icon::X,
                                14.,
                                muted,
                                "Remove the address",
                                palette,
                                cx.listener(move |this, _, _, cx| {
                                    let alias = remove.clone();
                                    this.command(cx, |conversation| {
                                        caelum_core::RoomCommand::RemoveAlias {
                                            conversation,
                                            alias,
                                        }
                                    })
                                }),
                            )
                            .icon_at_end(),
                        )
                    }),
            );
        }
        if settings.can_change_aliases {
            addresses = addresses.child(field_row(
                "info-alias",
                "New address",
                &self.rooms.alias,
                "Add",
                palette,
                window,
                cx,
                |this, window, cx| this.add_alias(window, cx),
            ));
        }
        if let Some(published) = settings.published {
            let text = if published {
                format!("Listed in the room directory of {own_server}.")
            } else {
                format!("Not listed in the room directory of {own_server}.")
            };
            addresses = addresses.child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(icon(Icon::Globe, 18., muted))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .t_small()
                            .text_color(palette.foreground)
                            .child(text),
                    )
                    .when(settings.can_publish, |d| {
                        d.child(button(
                            "info-publish",
                            if published { "Unlist" } else { "List" },
                            ButtonKind::Outline,
                            palette,
                            cx.listener(move |this, _, _, cx| {
                                this.command(cx, |conversation| {
                                    caelum_core::RoomCommand::SetPublished {
                                        conversation,
                                        published: !published,
                                    }
                                })
                            }),
                        ))
                    }),
            );
        }
        addresses
    }

    /// Who may join.
    fn render_join_rule(
        &self,
        settings: &RoomSettings,
        palette: &Palette,
        cx: &Context<Self>,
    ) -> gpui::Div {
        let mut join = section("Who can join", palette);
        let rule = self.open.restricting.unwrap_or(settings.join_rule);
        if settings.can_change_join_rule {
            let mut rules = vec![JoinRule::Invite, JoinRule::Knock, JoinRule::Public];
            let spaces = self
                .chat
                .read(cx)
                .active()
                .map(|account| choosable_spaces(&account.spaces, settings))
                .unwrap_or_default();
            if !spaces.is_empty() {
                if settings.can_knock_restrict {
                    rules.insert(1, JoinRule::KnockRestricted);
                }
                if settings.can_restrict {
                    rules.insert(1, JoinRule::Restricted);
                }
            }
            if !rules.contains(&rule) {
                rules.insert(0, rule);
            }
            join = join.child(choices(
                "join-rule",
                rules
                    .into_iter()
                    .map(|r| (r, r.label(), join_rule_meaning(r)))
                    .collect(),
                rule,
                palette,
                cx,
                |this, rule, cx| this.pick_join_rule(rule, cx),
            ));
            if rule.by_space() {
                join = join.child(self.render_join_spaces(spaces, rule, settings, palette, cx));
            }
        } else {
            let names: Vec<&str> = settings
                .join_spaces
                .iter()
                .filter_map(|space| space.name.as_deref())
                .collect();
            join = join.child(div().t_small().text_color(palette.foreground).child(
                match rule.by_space() && !names.is_empty() {
                    true => format!("{}: {}", rule.label(), names.join(", ")),
                    false => rule.label().to_owned(),
                },
            ));
        }
        join
    }

    /// Who may read what was written, and how long it stays.
    fn render_history(
        &self,
        settings: &RoomSettings,
        palette: &Palette,
        cx: &Context<Self>,
    ) -> gpui::Div {
        let muted = palette.muted_foreground;
        let mut history = section("Who can read the history", palette);
        if settings.can_change_history {
            history = history.child(choices(
                "history",
                [
                    HistoryVisibility::Shared,
                    HistoryVisibility::Invited,
                    HistoryVisibility::Joined,
                    HistoryVisibility::WorldReadable,
                ]
                .into_iter()
                .map(|h| (h, h.label(), history_meaning(h)))
                .collect(),
                settings.history,
                palette,
                cx,
                |this, visibility, cx| {
                    this.command(cx, |conversation| {
                        caelum_core::RoomCommand::SetHistoryVisibility {
                            conversation,
                            visibility,
                        }
                    })
                },
            ));
        } else {
            history = history.child(
                div()
                    .t_small()
                    .text_color(palette.foreground)
                    .child(settings.history.label()),
            );
        }
        // How long messages stay, where the room limits it.
        if let Some(lifetime) = settings.message_lifetime {
            let span = lifetime_text(lifetime.max_ms);
            history = history.child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(icon(Icon::Clock, 18., muted))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .t_small()
                            .text_color(palette.foreground)
                            .child(if lifetime.enforced {
                                format!("Messages are deleted after {span}.")
                            } else {
                                format!("The room asks servers to delete messages after {span}.")
                            }),
                    ),
            );
        }
        history
    }

    /// Turning on encryption, which is for good.
    fn render_turn_on_encryption(&self, palette: &Palette, cx: &Context<Self>) -> gpui::Div {
        let confirming = self.open.confirm == Some(Confirm::Encrypt);
        let mut encryption = section("Encryption", palette).child(
            div()
                .flex()
                .items_center()
                .gap_3()
                .child(icon(Icon::LockOpen, 18., palette.destructive))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .t_small()
                        .text_color(palette.foreground)
                        .child("Messages here are not end-to-end encrypted."),
                )
                .when(!confirming, |d| {
                    d.child(button(
                        "info-encrypt",
                        "Turn on",
                        ButtonKind::Outline,
                        palette,
                        cx.listener(|this, _, _, cx| {
                            this.open.confirm = Some(Confirm::Encrypt);
                            cx.notify();
                        }),
                    ))
                }),
        );
        if confirming {
            encryption = encryption.child(confirm_box(
                "Turn on end-to-end encryption? It cannot be turned off again. People \
                 reading the room on the web without joining it, and bots that do not \
                 support encryption, will no longer read new messages.",
                "Turn on",
                false,
                palette,
                cx,
                |this, cx| {
                    this.open.confirm = None;
                    this.command(cx, |conversation| {
                        caelum_core::EncryptionCommand::SetEncryption {
                            conversation,
                            enabled: true,
                        }
                    })
                },
            ));
        }
        encryption
    }

    /// The room's version, and moving it to a new one.
    fn render_room_version(
        &self,
        settings: &RoomSettings,
        palette: &Palette,
        cx: &Context<Self>,
    ) -> gpui::Div {
        let muted = palette.muted_foreground;
        let mut version = section("Room version", palette).child(
            div()
                .flex()
                .items_center()
                .gap_3()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .t_small()
                        .text_color(palette.foreground)
                        .child(if settings.version.is_empty() {
                            "Unknown".to_owned()
                        } else {
                            format!("Version {}", settings.version)
                        }),
                )
                .when(
                    settings.can_upgrade
                        && settings.successor.is_none()
                        && self.open.confirm != Some(Confirm::Upgrade),
                    |d| {
                        d.child(button(
                            "info-upgrade",
                            "Upgrade",
                            ButtonKind::Outline,
                            palette,
                            cx.listener(|this, _, _, cx| {
                                this.open.confirm = Some(Confirm::Upgrade);
                                cx.notify();
                            }),
                        ))
                    },
                ),
        );
        if self.open.confirm == Some(Confirm::Upgrade) {
            version = version.child(confirm_box(
                "Upgrade the room to your server's preferred version? This makes a new room \
                 with the same name and settings, and this one tells its members to move \
                 there. Its history stays here.",
                "Upgrade",
                false,
                palette,
                cx,
                |this, cx| {
                    this.open.confirm = None;
                    this.command(cx, caelum_core::RoomCommand::UpgradeRoom)
                },
            ));
        }
        if let Some(predecessor) = settings.predecessor.clone() {
            let known = self
                .chat
                .read(cx)
                .active()
                .is_some_and(|a| a.conversations.get(&predecessor).is_some());
            version =
                version.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_3()
                        .child(icon(Icon::Clock, 18., muted))
                        .child(
                            div().flex_1().min_w_0().t_small().text_color(muted).child(
                                "It replaced an older room, which keeps the earlier messages.",
                            ),
                        )
                        .when(known, |d| {
                            d.child(button(
                                "info-predecessor",
                                "Open",
                                ButtonKind::Outline,
                                palette,
                                cx.listener(move |this, _, window, cx| {
                                    this.open.show_details = false;
                                    this.leave_timeline(window, cx);
                                    this.open_conversation(predecessor.clone(), cx);
                                }),
                            ))
                        }),
                );
        }
        version
    }

    /// Gives the room the address the field holds.
    pub(super) fn add_alias(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let alias = self.rooms.alias.read(cx).value().trim().to_owned();
        if alias.is_empty() {
            return;
        }
        self.chat.update(cx, |chat, _| {
            chat.send_open(|conversation| caelum_core::RoomCommand::AddAlias {
                conversation,
                alias,
            })
        });
        self.rooms
            .alias
            .update(cx, |input, cx| input.set_value("", window, cx));
        cx.notify();
    }

    /// Changes who may join the open room. A rule that goes by a space
    /// takes those it went by, else those the room is in; without any, the
    /// user chooses one first.
    pub(super) fn pick_join_rule(&mut self, rule: JoinRule, cx: &mut Context<Self>) {
        self.open.restricting = None;
        if rule == JoinRule::Other {
            return;
        }
        let spaces = if rule.by_space() {
            self.default_join_spaces(cx)
        } else {
            Vec::new()
        };
        if rule.by_space() && spaces.is_empty() {
            self.open.restricting = Some(rule);
            return;
        }
        self.command(cx, |conversation| caelum_core::RoomCommand::SetJoinRule {
            conversation,
            rule,
            spaces,
        });
    }

    fn default_join_spaces(&self, cx: &gpui::App) -> Vec<ConversationId> {
        let chat = self.chat.read(cx);
        let (Some(account), Some(open)) = (chat.active(), &chat.active_conversation) else {
            return Vec::new();
        };
        let now: Vec<ConversationId> = account
            .details
            .get(open)
            .and_then(|details| details.room.as_ref())
            .map(|room| room.join_spaces.iter().map(|s| s.id.clone()).collect())
            .unwrap_or_default();
        if !now.is_empty() {
            return now;
        }
        let mut holding: Vec<ConversationId> = account
            .spaces
            .iter()
            .filter(|space| space.rooms.contains(open))
            .map(|space| space.id.clone())
            .collect();
        holding.sort();
        holding.dedup();
        holding
    }

    /// The spaces whose members may join the room, to add or take out.
    fn render_join_spaces(
        &self,
        spaces: Vec<(ConversationId, String)>,
        rule: JoinRule,
        settings: &RoomSettings,
        palette: &Palette,
        cx: &Context<Self>,
    ) -> gpui::Div {
        let chosen: Vec<ConversationId> =
            settings.join_spaces.iter().map(|s| s.id.clone()).collect();
        let chips = spaces.into_iter().map(|(id, name)| {
            let on = chosen.contains(&id);
            let mark = on.then(|| icon(Icon::Check, 14., palette.primary_foreground));
            let mut spaces = chosen.clone();
            match on {
                true => spaces.retain(|space| *space != id),
                false => spaces.push(id.clone()),
            }
            choice_chip(format!("join-space-{id}"), name, mark, on, palette).on_click(cx.listener(
                move |this, _, _, cx| {
                    // One has to stay: without any, nobody could join so.
                    if !spaces.is_empty() {
                        this.open.restricting = None;
                        let spaces = spaces.clone();
                        this.command(cx, |conversation| caelum_core::RoomCommand::SetJoinRule {
                            conversation,
                            rule,
                            spaces,
                        });
                    }
                    cx.notify();
                },
            ))
        });
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(div().t_meta().text_color(palette.muted_foreground).child(
                match chosen.is_empty() {
                    true => "Choose the space whose members may join",
                    false => "Members of these spaces may join",
                },
            ))
            .child(chip_row().children(chips))
    }
}

/// A list to pick one of, each choice saying what it means, with a dot by
/// the one chosen.
fn choices<T: Copy + PartialEq + 'static>(
    id: &'static str,
    options: Vec<(T, &'static str, &'static str)>,
    chosen: T,
    palette: &Palette,
    cx: &Context<CaelumApp>,
    pick: impl Fn(&mut CaelumApp, T, &mut Context<CaelumApp>) + Clone + 'static,
) -> gpui::Div {
    let mut list = radio_list();
    for (ix, (value, label, meaning)) in options.into_iter().enumerate() {
        let on = value == chosen;
        let pick = pick.clone();
        list = list.child(
            radio_row(
                gpui::ElementId::Name(format!("{id}-{ix}").into()),
                label,
                meaning,
                on,
                palette,
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                if !on {
                    pick(this, value, cx);
                }
                cx.notify();
            })),
        );
    }
    list
}

/// The spaces that can decide who may join a room: those the user is in, and
/// those that do now.
fn choosable_spaces(
    joined: &[caelum_core::Space],
    settings: &RoomSettings,
) -> Vec<(ConversationId, String)> {
    let mut spaces: Vec<(ConversationId, String)> = joined
        .iter()
        .map(|space| (space.id.clone(), space.name.clone()))
        .collect();
    for space in &settings.join_spaces {
        let name = space.name.clone();
        spaces.push((
            space.id.clone(),
            name.unwrap_or_else(|| "A space you are not in".to_owned()),
        ));
    }
    let mut seen = std::collections::HashSet::new();
    spaces.retain(|(id, _)| seen.insert(id.clone()));
    spaces
}

fn join_rule_meaning(rule: JoinRule) -> &'static str {
    match rule {
        JoinRule::Invite => "Members invite the people who join",
        JoinRule::Knock => "Others ask, and members with the right let them in",
        JoinRule::Public => "Whoever finds it can join",
        JoinRule::Restricted => "They join without an invitation",
        JoinRule::KnockRestricted => "Members with the right let the others in",
        JoinRule::Other => "Set in another client",
    }
}

fn history_meaning(history: HistoryVisibility) -> &'static str {
    match history {
        HistoryVisibility::Shared => "New members read everything sent before they joined",
        HistoryVisibility::Invited => "New members read from their invitation on",
        HistoryVisibility::Joined => "New members read only what is sent once they joined",
        HistoryVisibility::WorldReadable => "Even people who never joined can read it",
    }
}

/// A message lifetime in words, in the largest unit it is a whole number
/// of, such as "30 days" or "90 minutes". From a day on it is hours, and
/// from a week on days, rounded down.
fn lifetime_text(ms: u64) -> String {
    const MINUTE: u64 = 60_000;
    const HOUR: u64 = 60 * MINUTE;
    const DAY: u64 = 24 * HOUR;
    let (n, unit) = if ms >= DAY && ms.is_multiple_of(DAY) || ms >= 7 * DAY {
        (ms / DAY, "day")
    } else if ms >= HOUR && ms.is_multiple_of(HOUR) || ms >= DAY {
        (ms / HOUR, "hour")
    } else {
        ((ms / MINUTE).max(1), "minute")
    };
    if n == 1 {
        format!("1 {unit}")
    } else {
        format!("{n} {unit}s")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_is_there_when_something_is_on_it() {
        let group = Conversation::new("a", "A", ConversationKind::Group);
        let direct = Conversation::new("b", "B", ConversationKind::Direct);
        let labels = |conversation: &Conversation, details: &ConversationDetails, all| {
            pages_of(conversation, details, all)
                .iter()
                .map(|entry| entry.label)
                .collect::<Vec<_>>()
        };
        // Where a form of the server's has the settings, only those who may
        // change them have any.
        let mut details = ConversationDetails::default();
        assert!(labels(&group, &details, false).is_empty());
        details.can_configure = true;
        assert_eq!(labels(&group, &details, false), ["General"]);
        // Elsewhere, anyone may look up what is set.
        details.can_configure = false;
        details.room = Some(RoomSettings::default());
        assert_eq!(
            labels(&group, &details, true),
            ["General", "Addresses", "Access", "Advanced"]
        );
        // A chat of two has no name or address of its own.
        assert_eq!(labels(&direct, &details, true), ["Access"]);
    }

    #[test]
    fn lifetimes_read_in_their_largest_unit() {
        assert_eq!(lifetime_text(30 * 24 * 3_600_000), "30 days");
        assert_eq!(lifetime_text(24 * 3_600_000), "1 day");
        assert_eq!(lifetime_text(36 * 3_600_000), "36 hours");
        assert_eq!(lifetime_text(3_600_000), "1 hour");
        assert_eq!(lifetime_text(90 * 60_000), "90 minutes");
        assert_eq!(lifetime_text(15 * 60_000), "15 minutes");
        assert_eq!(lifetime_text(1_000), "1 minute");
        // Long ones go by days, rounded down.
        assert_eq!(lifetime_text(400 * 24 * 3_600_000 + 5), "400 days");
    }
}
