// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! What floats over the panes: the menus, and the quick switcher that
//! finds a conversation by name.

use crate::widgets::Button;
use crate::zoom::px;
use caelum_core::{AccountId, ConversationId, ConversationKind, Protocol};
use gpui::{
    AnyElement, Context, Entity, Focusable as _, FontWeight, InteractiveElement as _, IntoElement,
    KeyDownEvent, ParentElement as _, StatefulInteractiveElement as _, Styled as _, Subscription,
    Window, div, prelude::FluentBuilder as _,
};
use gpui_base::input::{Input, InputEvent, InputState};

use super::navigation::BackTarget;
use super::setup::new_field;
use super::{AddBox, CaelumApp, MenuKind, Panel};
use crate::PlatformHooks;
use crate::icons::{Icon, icon};
use crate::ime::Field;
use crate::motion::HoverFadeExt as _;
use crate::theme::{Palette, Type as _};
use crate::widgets::{MenuItem, avatar_or_image, menu};

/// The most matches the quick switcher lists.
const SWITCHER_MATCHES: usize = 8;

/// A message the switcher picks a conversation to forward to: another
/// one of the same account, as only it can send there.
#[derive(Clone)]
pub(super) struct Forwarding {
    account: AccountId,
    conversation: ConversationId,
    message_id: String,
}

/// A conversation the quick switcher offers.
#[derive(Clone)]
struct Match {
    account: AccountId,
    conversation: ConversationId,
    name: String,
    detail: String,
    avatar: Option<crate::images::Picture>,
    unread: u64,
}

/// The quick switcher.
pub(super) struct Switcher {
    pub shown: bool,
    pub input: Entity<InputState>,
    /// Which of its matches is chosen.
    pub chosen: usize,
    /// It picks where to forward this message to, instead of a conversation
    /// to open.
    pub forwarding: Option<Forwarding>,
}

impl Switcher {
    pub fn new(hooks: &PlatformHooks, window: &mut Window, cx: &mut Context<CaelumApp>) -> Self {
        Self {
            shown: false,
            input: new_field("Go to a conversation", Field::Prose, hooks, window, cx),
            chosen: 0,
            forwarding: None,
        }
    }

    pub fn subscription(&self, window: &mut Window, cx: &mut Context<CaelumApp>) -> Subscription {
        cx.subscribe_in(
            &self.input,
            window,
            |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::PressEnter { .. } => this.switcher_open_chosen(window, cx),
                InputEvent::Change => {
                    this.switcher.chosen = 0;
                    cx.notify();
                }
                _ => {}
            },
        )
    }
}

impl CaelumApp {
    /// Closes the menu, for a choice made in it.
    pub(super) fn menu_action(
        &self,
        cx: &Context<Self>,
        act: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> impl Fn(&mut Window, &mut gpui::App) + 'static {
        let entity = cx.entity();
        move |window, cx| {
            entity.update(cx, |this, cx| {
                this.open.menu = None;
                act(this, window, cx);
                cx.notify();
            })
        }
    }

    fn account_menu(&self, narrow: bool, cx: &Context<Self>) -> Vec<MenuItem> {
        let chat = self.chat.read(cx);
        let palette = Palette::get(cx);
        let mut items = Vec::new();
        let Some(account) = chat.active() else {
            return items;
        };
        let protocol = account.protocol;
        // The accounts to switch to, here on every screen size: the
        // account panel at the sidebar's foot opens this menu.
        {
            let hover = palette.fill_hover;
            for other in chat.signed_in() {
                let id = other.id.clone();
                let active = other.id == account.id;
                let entity = cx.entity();
                items.push(MenuItem::Element(
                    Button::new(gpui::ElementId::Name(
                        format!("menu-acct-{}", other.id).into(),
                    ))
                    .accessibility_label(other.user_id.clone())
                    .flex()
                    .items_center()
                    .gap_3()
                    // The same inset as the menu's actions, so the avatars
                    // line up with their icons.
                    .px_2()
                    .py_2()
                    .rounded(px(6.))
                    .cursor_pointer()
                    .hover_fade(gpui::transparent_black(), hover)
                    .on_click(move |_, _, cx| {
                        let id = id.clone();
                        entity.update(cx, |this, cx| {
                            this.open.menu = None;
                            if this.chat.read(cx).active_account.as_ref() == Some(&id) {
                                cx.notify();
                                return;
                            }
                            this.open = Default::default();
                            this.chat.update(cx, |chat, cx| chat.select_account(id, cx));
                            this.messages.clear();
                            cx.notify();
                        });
                    })
                    .child(super::account_avatar(chat, other, 32., &palette))
                    .child(
                        div().flex().flex_col().flex_1().min_w_0().child(
                            div()
                                .truncate()
                                .t_small()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.foreground)
                                .child(other.user_id.clone()),
                        ),
                    )
                    .when(active, |d| d.child(icon(Icon::Check, 16., palette.brand)))
                    .into_any_element(),
                ));
            }
            items.push(MenuItem::action(
                "menu-add-account",
                Icon::Plus,
                "Add an account",
                self.menu_action(cx, |this, window, cx| this.start_adding_account(window, cx)),
            ));
            items.push(MenuItem::Separator);
        }
        items.extend(self.new_chat_menu(protocol, cx));
        if account.encryption.is_some() {
            let panel = self.security.clone();
            let id = account.id.clone();
            items.push(MenuItem::action(
                "menu-encryption",
                Icon::KeyRound,
                "Encryption and recovery",
                self.menu_action(cx, move |_, window, cx| {
                    panel.update(cx, |panel, cx| panel.open(&id, window, cx));
                }),
            ));
        }
        let panel = self.settings.clone();
        let id = account.id.clone();
        items.push(MenuItem::action(
            "menu-settings",
            Icon::Settings,
            "Account settings",
            self.menu_action(cx, move |_, window, cx| {
                panel.update(cx, |panel, cx| panel.open(&id, window, cx));
            }),
        ));
        items.push(MenuItem::action(
            "menu-directory",
            Icon::BookOpen,
            "Browse public rooms",
            self.menu_action(cx, |this, window, cx| this.open_directory(window, cx)),
        ));
        items.push(MenuItem::Separator);
        if !narrow {
            items.push(MenuItem::action(
                "menu-density",
                Icon::LayoutGrid,
                if chat.compact() {
                    "Use roomy messages"
                } else {
                    "Use compact messages"
                },
                self.menu_action(cx, |this, _, cx| {
                    this.chat.update(cx, |chat, cx| chat.toggle_compact(cx))
                }),
            ));
        }
        // Each swatch is 28px in a 44px button: its edge is 8px in, where
        // the menu's icons are.
        let mut colors = div().flex().items_center().justify_between().pb_1();
        for (name, fill) in [
            ("Default", None),
            ("Teal", Some(0x117480)),
            ("Blue", Some(0x3963bb)),
            ("Violet", Some(0x8250b8)),
            ("Rose", Some(0xb33b66)),
            ("Orange", Some(0xac501a)),
        ] {
            let selected = chat.account_color(&account.id) == fill;
            let id = account.id.clone();
            let choose = self.menu_action(cx, move |this, _, cx| {
                this.chat
                    .update(cx, |chat, cx| chat.set_account_color(id.clone(), fill, cx));
            });
            let bg = fill
                .map(|rgb| gpui::rgb(rgb).into())
                .unwrap_or(palette.muted);
            let label = format!("{name} account avatar");
            let swatch = Button::new(gpui::ElementId::Name(format!("avatar-{name}").into()))
                .accessibility_label(label.clone())
                .selected(selected)
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .size(px(44.))
                .cursor_pointer()
                .on_click(move |_, window, cx| choose(window, cx))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .size(px(28.))
                        .bg(bg)
                        .rounded_full()
                        .when(selected || fill.is_none(), |d| {
                            d.child(icon(
                                if selected { Icon::Check } else { Icon::X },
                                16.,
                                crate::theme::contrasting_ink(bg),
                            ))
                        }),
                );
            colors = colors.child(crate::widgets::with_tooltip(swatch, label));
        }
        items.push(MenuItem::Element(
            div()
                .flex()
                .flex_col()
                .child(
                    div()
                        .px_2()
                        .pt_2()
                        .t_meta()
                        .text_color(palette.muted_foreground)
                        .child("Account avatar on this device"),
                )
                .child(colors)
                .into_any_element(),
        ));
        items.push(MenuItem::Separator);
        let panel = self.about.clone();
        items.push(MenuItem::action(
            "menu-about",
            Icon::Info,
            format!("About {}", crate::app_name()),
            self.menu_action(cx, move |_, _, cx| {
                panel.update(cx, |panel, cx| panel.open(cx))
            }),
        ));
        items.push(MenuItem::danger(
            "menu-sign-out",
            Icon::LogOut,
            "Sign out…",
            self.menu_action(cx, |this, _, _| this.confirm_sign_out = true),
        ));
        // Closing the window does not quit then.
        if self.hooks.runs_on() {
            items.push(MenuItem::action(
                "menu-quit",
                Icon::X,
                format!("Quit {}", crate::app_name()),
                self.menu_action(cx, |_, _, cx| cx.quit()),
            ));
        }
        items
    }

    fn new_chat_menu(&self, protocol: Protocol, cx: &Context<Self>) -> Vec<MenuItem> {
        let mut items = vec![
            MenuItem::action(
                "menu-contact",
                Icon::UserPlus,
                match protocol {
                    Protocol::Matrix => "Start a chat",
                    Protocol::Xmpp => "Add a contact",
                },
                self.menu_action(cx, |this, window, cx| {
                    this.add_box = None;
                    this.toggle_add_box(AddBox::Contact, window, cx)
                }),
            ),
            MenuItem::action(
                "menu-join",
                Icon::Hash,
                "Join a group chat",
                self.menu_action(cx, |this, window, cx| {
                    this.add_box = None;
                    this.toggle_add_box(AddBox::Room, window, cx)
                }),
            ),
            MenuItem::action(
                "menu-create",
                Icon::Users,
                "New group chat",
                self.menu_action(cx, |this, window, cx| {
                    this.add_box = None;
                    this.toggle_add_box(AddBox::Create, window, cx)
                }),
            ),
        ];
        if protocol.capabilities().spaces {
            items.push(MenuItem::action(
                "menu-create-space",
                Icon::Layers,
                "New space",
                self.menu_action(cx, |this, window, cx| {
                    this.add_box = None;
                    this.toggle_add_box(AddBox::Space, window, cx)
                }),
            ));
        }
        items
    }

    pub(super) fn call_menu(&self, cx: &Context<Self>) -> Vec<MenuItem> {
        let item = |id: &'static str, shows, label: &'static str, video, legacy| {
            let call = self.menu_action(cx, move |this, _, cx| this.call(video, legacy, cx));
            MenuItem::action(id, shows, label, call)
        };
        let mut items = vec![
            item("call-voice", Icon::Phone, "Voice call", false, false),
            item("call-video", Icon::Video, "Video call", true, false),
        ];
        if self.chat.read(cx).offers_legacy_calls() {
            items.extend([
                MenuItem::Separator,
                item(
                    "call-legacy-voice",
                    Icon::Phone,
                    "Legacy voice call",
                    false,
                    true,
                ),
                item(
                    "call-legacy-video",
                    Icon::Video,
                    "Legacy video call",
                    true,
                    true,
                ),
            ]);
        }
        items
    }

    fn room_menu(&self, narrow: bool, cx: &Context<Self>) -> Vec<MenuItem> {
        let chat = self.chat.read(cx);
        let mut items = Vec::new();
        let Some(account) = chat.active() else {
            return items;
        };
        let Some(conversation) = chat
            .active_conversation
            .as_ref()
            .and_then(|id| account.conversations.get(id))
        else {
            return items;
        };
        let group = conversation.kind == ConversationKind::Group;
        items.push(MenuItem::action(
            "menu-details",
            Icon::Info,
            if group { "Room info" } else { "Contact info" },
            self.menu_action(cx, |this, window, cx| {
                if !this.open.show_details {
                    this.toggle_details(window, cx);
                }
            }),
        ));
        if narrow && account.protocol.features().threads && chat.thread.is_none() {
            items.push(MenuItem::action(
                "menu-threads",
                Icon::MessagesSquare,
                "Threads",
                self.menu_action(cx, |this, window, cx| {
                    this.leave_timeline(window, cx);
                    this.open = Default::default();
                    this.chat
                        .update(cx, |chat, cx| chat.list_threads(false, cx));
                }),
            ));
        }
        items.push(MenuItem::action(
            "menu-notify",
            Icon::Bell,
            "Notifications",
            self.menu_action(cx, |this, _, _| {
                this.open.panel = Some(Panel::Notify);
            }),
        ));
        if account.protocol.capabilities().organize && conversation.invite.is_none() {
            let favourite = conversation.favourite;
            items.push(MenuItem::action(
                "menu-favourite",
                if favourite { Icon::StarOff } else { Icon::Star },
                if favourite {
                    "Remove from favourites"
                } else {
                    "Add to favourites"
                },
                self.menu_action(cx, move |this, _, cx| {
                    this.chat.update(cx, |chat, _| {
                        chat.send_open(|conversation| caelum_core::ConversationCommand::SetTag {
                            conversation,
                            tag: caelum_core::ConversationTag::Favourite,
                            on: !favourite,
                        })
                    })
                }),
            ));
            // Marking it unread is for later: the conversation closes, so
            // reading it does not clear the mark at once.
            items.push(MenuItem::action(
                "menu-unread",
                Icon::CircleDot,
                "Mark as unread",
                self.menu_action(cx, |this, window, cx| {
                    this.chat.update(cx, |chat, _| {
                        chat.send_open(|conversation| {
                            caelum_core::ConversationCommand::SetMarkedUnread {
                                conversation,
                                unread: true,
                            }
                        })
                    });
                    this.back(window, cx);
                }),
            ));
        }
        let encrypted_panel = account.security.contains_key(&conversation.id);
        if encrypted_panel || conversation.peer.is_some() {
            items.push(MenuItem::action(
                "menu-security",
                if conversation.peer.is_some() {
                    Icon::ShieldCheck
                } else {
                    Icon::Lock
                },
                if conversation.peer.is_some() {
                    "Verification"
                } else {
                    "Encryption"
                },
                self.menu_action(cx, |this, _, _| {
                    this.open.panel = Some(Panel::Security);
                }),
            ));
        }
        if group {
            items.push(MenuItem::Separator);
            items.push(MenuItem::danger(
                "menu-leave",
                Icon::DoorOpen,
                format!("Leave {}…", conversation.name),
                self.menu_action(cx, |this, _, _| this.ask_to_leave()),
            ));
        }
        items
    }

    /// The open menu, over everything, with a layer under it that closes it
    /// on a click elsewhere.
    ///
    /// `shown` runs from 0 to 1 as it opens; closing, it runs back with the
    /// last menu shown and lets clicks through.
    pub(super) fn render_menu(
        &self,
        palette: &Palette,
        narrow: bool,
        shown: f32,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let closing = self.open.menu.is_none();
        let (kind, mut at) = self.open.menu.or(self.menu_last)?;
        let items = match kind {
            MenuKind::Account => self.account_menu(narrow, cx),
            MenuKind::NewChat => {
                let protocol = self.chat.read(cx).active()?.protocol;
                self.new_chat_menu(protocol, cx)
            }
            MenuKind::Call => self.call_menu(cx),
            MenuKind::Room => self.room_menu(narrow, cx),
            MenuKind::Message => self.message_menu(cx),
            MenuKind::Attach => {
                let mut items = vec![
                    MenuItem::action(
                        "menu-file",
                        Icon::Paperclip,
                        "Attach a file",
                        self.menu_action(cx, |this, _, cx| this.attach(cx)),
                    ),
                    MenuItem::action(
                        "menu-location",
                        Icon::MapPin,
                        "Share a location",
                        self.menu_action(cx, |this, window, cx| this.start_location(window, cx)),
                    ),
                ];
                if self.chat.read(cx).capabilities().polls {
                    items.push(MenuItem::action(
                        "menu-poll",
                        Icon::ChartBar,
                        "Create a poll",
                        self.menu_action(cx, |this, window, cx| this.start_poll(window, cx)),
                    ));
                }
                items
            }
        };
        if items.is_empty() {
            return None;
        }
        let viewport = window.viewport_size();
        let max_width = (viewport.width - px(16.)).min(px(320.));
        // It keeps clear of the system's bars and of the on-screen keyboard,
        // which is above the lower one.
        let bars = self.hooks.safe_area();
        let keyboard = px(self.hooks.keyboard_height());
        if kind == MenuKind::Attach {
            at.origin.y -= keyboard;
        }
        let top = px(bars.top);
        let bottom = viewport.height - px(bars.bottom) - keyboard;
        // A message's menu opens at the pointer, as context menus do; the
        // others under the button that opened them.
        let context = kind == MenuKind::Message;
        let gap = px(4.);
        // Rightward from the pointer or the button's left edge, else
        // leftward from the pointer or its right edge, as the widest menu
        // fits; on a phone, where neither may, from the edge nearer to the
        // window's, and moved in by as much as this menu needs.
        let edge = px(8.);
        let aside = if context { px(2.) } else { px(0.) };
        let rightward = at.left() + aside + max_width <= viewport.width - edge
            || at.right() - aside - max_width < edge && at.center().x < viewport.width / 2.;
        // Near the bottom, as from the account panel, it opens upward. The
        // keyboard leaves little room: then it opens to where there is more.
        let upward = at.center().y > bottom * if keyboard > px(0.) { 0.5 } else { 0.6 };
        // It grows out of where it was opened from.
        let drift = px(6. * (1. - shown)) * if upward { 1. } else { -1. };
        let corner = gpui::point(
            match rightward {
                true => at.left() + aside,
                false => at.right() - aside,
            },
            match upward {
                true => at.top() - gap,
                false => at.bottom() + gap,
            },
        );
        let placed = gpui::anchored()
            .position(corner)
            .anchor(match (rightward, upward) {
                (true, true) => gpui::Anchor::BottomLeft,
                (true, false) => gpui::Anchor::TopLeft,
                (false, true) => gpui::Anchor::BottomRight,
                (false, false) => gpui::Anchor::TopRight,
            })
            .snap_to_window_with_margin(edge)
            .child(
                div()
                    .relative()
                    .top(drift)
                    .opacity(shown)
                    .debug_selector(|| "open-menu".into())
                    .child(
                        menu(items, palette)
                            .max_w(max_width)
                            .max_h(if upward {
                                at.top() - gap - edge - top
                            } else {
                                bottom - at.bottom() - gap - edge
                            })
                            .overflow_y_scroll(),
                    )
                    .children(crate::motion::inert(closing)),
            );
        Some(
            div()
                .id("menu-layer")
                .absolute()
                .inset_0()
                .when(!closing, |d| {
                    d.occlude().on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.open.menu = None;
                            this.open.confirm_delete = false;
                            cx.notify();
                        }),
                    )
                })
                .child(placed)
                .into_any_element(),
        )
    }

    // ── quick switcher ────────────────────────────────────────────────────

    pub(super) fn open_switcher(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open.menu = None;
        self.open.emoji = None;
        self.switcher.forwarding = None;
        self.switcher.shown = true;
        self.switcher.chosen = 0;
        self.switcher.input.update(cx, |input, cx| {
            input.set_value("", window, cx);
            input.set_placeholder("Go to a conversation", window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    /// Opens the switcher to choose where to forward a message of the open
    /// conversation.
    pub(super) fn start_forward(
        &mut self,
        message_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let chat = self.chat.read(cx);
        let (Some(account), Some(conversation)) = (
            chat.active_account.clone(),
            chat.active_conversation.clone(),
        ) else {
            return;
        };
        self.open_switcher(window, cx);
        self.switcher.input.update(cx, |input, cx| {
            input.set_placeholder("Choose a conversation", window, cx);
        });
        self.switcher.forwarding = Some(Forwarding {
            account,
            conversation,
            message_id,
        });
    }

    pub(super) fn close_switcher(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.switcher.shown = false;
        self.switcher.forwarding = None;
        window.focus(&self.focus, cx);
        cx.notify();
    }

    /// Conversations of every account whose name or address contains what
    /// was typed; with nothing typed, the most recent ones, unread first.
    fn switcher_matches(&self, cx: &gpui::App) -> Vec<Match> {
        let query = self.switcher.input.read(cx).value().trim().to_lowercase();
        let chat = self.chat.read(cx);
        let mut found: Vec<(u8, i64, Match)> = Vec::new();
        let forwarding = self.switcher.forwarding.as_ref();
        for account in chat.signed_in() {
            if forwarding.is_some_and(|f| f.account != account.id) {
                continue;
            }
            for c in account.conversations.items() {
                // A message goes to a conversation the user is in, other
                // than its own.
                if forwarding.is_some_and(|f| f.conversation == c.id || c.pending()) {
                    continue;
                }
                let name = c.name.to_lowercase();
                let rank = if query.is_empty() {
                    u8::from(c.unread == 0)
                } else if name.starts_with(&query) {
                    0
                } else if name.split_whitespace().any(|w| w.starts_with(&query)) {
                    1
                } else if name.contains(&query) || c.id.0.to_lowercase().contains(&query) {
                    2
                } else {
                    continue;
                };
                found.push((
                    rank,
                    -c.last_activity_ms.unwrap_or(0),
                    Match {
                        account: account.id.clone(),
                        conversation: c.id.clone(),
                        name: c.name.clone(),
                        detail: account.user_id.clone(),
                        avatar: account.avatar_image(c.avatar.as_deref()),
                        unread: c.unread,
                    },
                ));
            }
        }
        found.sort_by_key(|(rank, recent, _)| (*rank, *recent));
        found
            .into_iter()
            .take(SWITCHER_MATCHES)
            .map(|(_, _, m)| m)
            .collect()
    }

    fn switcher_open(&mut self, m: &Match, window: &mut Window, cx: &mut Context<Self>) {
        self.switcher.shown = false;
        if let Some(forwarding) = self.switcher.forwarding.take()
            && let Some(account) = self.chat.read(cx).account(&forwarding.account)
        {
            account.send(caelum_core::MessageCommand::Forward {
                conversation: forwarding.conversation,
                message_id: forwarding.message_id,
                to: m.conversation.clone(),
            });
        }
        if self.chat.read(cx).active_account.as_ref() != Some(&m.account) {
            self.open = Default::default();
            let account = m.account.clone();
            self.chat
                .update(cx, |chat, cx| chat.select_account(account, cx));
        }
        self.open_conversation(m.conversation.clone(), cx);
        self.composer
            .update(cx, |composer, cx| composer.focus(window, cx));
        cx.notify();
    }

    pub(super) fn switcher_open_chosen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let matches = self.switcher_matches(cx);
        if let Some(m) = matches.get(self.switcher.chosen.min(matches.len().saturating_sub(1))) {
            self.switcher_open(m, window, cx);
        }
    }

    fn switcher_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let count = self.switcher_matches(cx).len();
        match event.keystroke.key.as_str() {
            "down" if count > 0 => self.switcher.chosen = (self.switcher.chosen + 1) % count,
            "up" if count > 0 => self.switcher.chosen = (self.switcher.chosen + count - 1) % count,
            "escape" => self.close_switcher(window, cx),
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    /// `shown` runs from 0 to 1 as it opens, and back as it closes.
    pub(super) fn render_switcher(
        &self,
        palette: &Palette,
        shown: f32,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let closing = !self.switcher.shown;
        let forwarding = self.switcher.forwarding.is_some();
        let matches = self.switcher_matches(cx);
        let chosen = self.switcher.chosen.min(matches.len().saturating_sub(1));
        let several_accounts = !forwarding && self.chat.read(cx).signed_in().nth(1).is_some();
        let focused = self
            .switcher
            .input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window);
        let rows = matches.into_iter().enumerate().map(|(ix, m)| {
            let on = ix == chosen;
            let hover = palette.accent;
            let open = m.clone();
            Button::new(("switch", ix))
                .accessibility_label(m.name.clone())
                .flex()
                .items_center()
                .gap_3()
                .px_3()
                .py_2()
                .rounded(px(8.))
                .cursor_pointer()
                .hover_fade(
                    if on {
                        palette.accent
                    } else {
                        gpui::transparent_black()
                    },
                    hover,
                )
                .on_click(
                    cx.listener(move |this, _, window, cx| this.switcher_open(&open, window, cx)),
                )
                .child(avatar_or_image(
                    m.avatar.clone(),
                    &m.conversation.0,
                    &m.name,
                    28.,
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
                                .truncate()
                                .t_small()
                                .font_weight(if m.unread > 0 {
                                    FontWeight::MEDIUM
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(palette.foreground)
                                .child(m.name.clone()),
                        )
                        .when(several_accounts, |d| {
                            d.child(
                                div()
                                    .truncate()
                                    .t_meta()
                                    .text_color(palette.muted_foreground)
                                    .child(m.detail.clone()),
                            )
                        }),
                )
                .when(on, |d| {
                    d.child(icon(Icon::CornerDownLeft, 14., palette.muted_foreground))
                })
        });
        let ring = palette.ring;
        let card = div()
            .id("switcher")
            .flex()
            .flex_col()
            .gap_2()
            .w_full()
            .max_w(px(520.))
            .p_2()
            .rounded(px(14.))
            .border_1()
            .border_color(palette.border)
            .bg(palette.elevated)
            .shadow_lg()
            .occlude()
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                this.switcher_key(event, window, cx)
            }))
            .when(forwarding, |d| {
                d.child(
                    div()
                        .px_3()
                        .pt_1()
                        .t_small()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.foreground)
                        .child("Forward to"),
                )
            })
            .child(
                gpui_base::InputBase::new("switcher-field")
                    .accessibility_label(if forwarding {
                        "Forward to a conversation"
                    } else {
                        "Go to a conversation"
                    })
                    .focused(focused)
                    .flex()
                    .items_center()
                    .gap_2()
                    .h(px(44.))
                    .px_3()
                    .rounded(px(10.))
                    .border_1()
                    .border_color(palette.input)
                    .bg(palette.background)
                    .t_body()
                    .text_color(palette.foreground)
                    .styles(move |s| s.focused(move |f| f.border_color(ring)))
                    .child(icon(
                        if forwarding {
                            Icon::Forward
                        } else {
                            Icon::Search
                        },
                        16.,
                        palette.muted_foreground,
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&self.switcher.input))
                            .child(crate::widgets::touch_handles(&self.switcher.input, palette)),
                    ),
            )
            .child(div().flex().flex_col().children(rows))
            .when(self.switcher_matches(cx).is_empty(), |d| {
                d.child(
                    div()
                        .px_3()
                        .py_4()
                        .t_small()
                        .text_color(palette.muted_foreground)
                        .child("No conversation has that name."),
                )
            })
            .child(
                div()
                    .flex()
                    .gap_3()
                    .px_3()
                    // As far from the rule as from the card's edge.
                    .pt_2()
                    .border_t_1()
                    .border_color(palette.border)
                    .t_meta()
                    .text_color(palette.muted_foreground)
                    .child("↑↓ to choose")
                    .child(if forwarding {
                        "Enter to forward there"
                    } else {
                        "Enter to open"
                    })
                    .child("Esc to close"),
            );
        Some(
            div()
                .id("switcher-layer")
                .absolute()
                .inset_0()
                .flex()
                .justify_center()
                .items_start()
                .pt(px(96.))
                .px_4()
                .bg(gpui::black().opacity(0.35 * shown))
                .when(!closing, |d| {
                    d.occlude().on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(|this, _, window, cx| this.close_switcher(window, cx)),
                    )
                })
                .child(
                    div()
                        .w_full()
                        .flex()
                        .justify_center()
                        .relative()
                        .top(px(-8. * (1. - shown)))
                        .opacity(shown)
                        .child(card)
                        .children(crate::motion::inert(closing)),
                )
                .into_any_element(),
        )
    }

    /// The conversation `step` rows away from the open one in the list.
    pub(super) fn step_conversation(&mut self, step: isize, cx: &mut Context<Self>) {
        let shown = self.shown_conversations(cx);
        if shown.is_empty() {
            return;
        }
        let current = self
            .chat
            .read(cx)
            .active_conversation
            .as_ref()
            .and_then(|id| shown.iter().position(|c| c == id));
        let next = match current {
            Some(ix) => (ix as isize + step).rem_euclid(shown.len() as isize) as usize,
            None if step > 0 => 0,
            None => shown.len() - 1,
        };
        self.open_conversation(shown[next].clone(), cx);
    }

    /// Escape: closes what is on top, but on wide windows leaves the
    /// conversation itself open.
    pub(super) fn dismiss(&mut self, narrow: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.camera.is_some() {
            self.close_camera();
            return;
        }
        if self.switcher.shown {
            self.close_switcher(window, cx);
            return;
        }
        if self.open.menu.take().is_some() {
            cx.notify();
            return;
        }
        if self.viewing() {
            self.close_viewer(cx);
            return;
        }
        if self.call_fills(cx) {
            self.call.update(cx, |call, cx| call.set_full(false, cx));
            return;
        }
        let bare_chat = {
            let chat = self.chat.read(cx);
            chat.active_conversation.is_some()
                && chat.thread.is_none()
                && chat.thread_list.is_none()
                && chat.search.is_none()
                && self.open.emoji.is_none()
                && self.open.jumped.is_none()
                && !self.open.confirm_leave
                && self.open.panel.is_none()
                && !self.open.show_details
                && !self.media.recording()
                && self.open.editing.is_none()
                && self.open.replying_to.is_none()
                && self.open.poll.is_none()
                && self.open.location.is_none()
                && self.open.attached.is_empty()
        };
        // A dialog over it goes first.
        let bare_chat = bare_chat && matches!(self.back_target(cx), Some(BackTarget::Chat));
        if narrow || !bare_chat {
            self.system_back(window, cx);
        } else {
            // Nothing left to close: back to writing.
            self.composer.update(cx, |s, cx| s.focus(window, cx));
        }
    }
}
