//! The root view: account rail, conversation list, timeline and composer,
//! laid out in three panes on wide windows and as a stack on phones.

use std::rc::Rc;

use chrono::{Datelike as _, Local, TimeZone as _};
use conflux_core::{ConversationKind, Message, MessageKind, MessageState, Protocol};
use gpui::{
    AnyElement, AppContext as _, Context, Entity, FollowMode, FontWeight, InteractiveElement as _,
    IntoElement, ListAlignment, ListState, ParentElement as _, Pixels, Render,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window, div, list,
    prelude::FluentBuilder as _, px, relative, size,
};
use gpui_base::input::{InputEvent, InputState, TextareaState};
use gpui_base::{Button, v_virtual_list};

use crate::PlatformHooks;
use crate::icons::{Icon, icon};
use crate::login::LoginView;
use crate::security::SecurityPanel;
use crate::state::{ChatEvent, ChatState, Connection};
use crate::theme::Palette;
use crate::widgets::{
    ButtonKind, avatar, badge, button, composer_field, icon_button, icon_button_in, text_field,
};

/// Windows narrower than this use the stacked phone layout.
const WIDE_LAYOUT: f32 = 720.;
const RAIL_WIDTH: f32 = 64.;
const SIDEBAR_WIDTH: f32 = 300.;
const CONVERSATION_ROW: f32 = 64.;
/// Whether Enter sends in the composer. Phones follow the mobile convention:
/// Enter starts a new line and the Send button sends.
const ENTER_SENDS: bool = !cfg!(target_os = "android");
/// Consecutive messages from one sender within this window share a header.
const GROUP_WINDOW_MS: i64 = 5 * 60 * 1000;

pub struct ConfluxApp {
    chat: Entity<ChatState>,
    hooks: PlatformHooks,
    login: Entity<LoginView>,
    security: Entity<SecurityPanel>,
    adding_account: bool,
    composer: Entity<TextareaState>,
    join_input: Entity<InputState>,
    joining: bool,
    confirm_sign_out: bool,
    /// Ids of the messages the list currently shows, to compute splices.
    shown: Vec<Message>,
    timeline: ListState,
    _subscriptions: Vec<Subscription>,
}

impl ConfluxApp {
    pub fn new(
        chat: Entity<ChatState>,
        hooks: PlatformHooks,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let login = cx.new(|cx| LoginView::new(chat.clone(), window, cx));
        let security = cx.new(|cx| SecurityPanel::new(chat.clone(), hooks.clone(), window, cx));
        let composer = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 6)
                .submit_on_enter(ENTER_SENDS)
                .placeholder("Message")
        });
        let join_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("#room:server or room@conference.server")
        });

        let timeline = ListState::new(0, ListAlignment::Bottom, px(800.));
        timeline.set_follow_mode(FollowMode::Tail);
        let weak_chat = chat.downgrade();
        timeline.set_scroll_handler(move |event, _window, cx| {
            // Near the top: fetch older history.
            if event.is_scrolled
                && event.visible_range.start <= 2
                && let Some(chat) = weak_chat.upgrade()
            {
                chat.update(cx, |chat, cx| chat.load_older(cx));
            }
        });

        let subscriptions = vec![
            cx.observe(&chat, |_, _, cx| cx.notify()),
            cx.observe(&login, |this, login, cx| {
                if login.read(cx).cancelled {
                    this.adding_account = false;
                }
                cx.notify();
            }),
            cx.subscribe(&chat, |this, chat, event: &ChatEvent, cx| match event {
                ChatEvent::TimelineChanged(account, conversation) => {
                    let chat = chat.read(cx);
                    if chat.active_account.as_ref() == Some(account)
                        && chat.active_conversation.as_ref() == Some(conversation)
                    {
                        this.sync_timeline(cx);
                    }
                }
                ChatEvent::LoginSucceeded(_) => {
                    this.adding_account = false;
                    this.sync_timeline(cx);
                }
                ChatEvent::LoginFailed(_) => {}
            }),
            cx.subscribe_in(
                &composer,
                window,
                |this, _, event: &InputEvent, window, cx| {
                    // gpui-base also reports the Enter that inserted a newline.
                    if let InputEvent::PressEnter { shift: false, .. } = event
                        && ENTER_SENDS
                    {
                        this.send(window, cx);
                    }
                },
            ),
            cx.subscribe_in(
                &join_input,
                window,
                |this, _, event: &InputEvent, window, cx| {
                    if let InputEvent::PressEnter { .. } = event {
                        this.join(window, cx);
                    }
                },
            ),
            cx.observe_window_appearance(window, |_, window, cx| {
                crate::theme::apply(window.appearance(), cx);
            }),
        ];

        Self {
            chat,
            hooks,
            login,
            security,
            adding_account: false,
            composer,
            join_input,
            joining: false,
            confirm_sign_out: false,
            shown: Vec::new(),
            timeline,
            _subscriptions: subscriptions,
        }
    }

    /// Brings the list in line with the active timeline by splicing only the
    /// range that changed, so the scroll position survives history loads.
    fn sync_timeline(&mut self, cx: &mut Context<Self>) {
        let messages: Vec<Message> = self
            .chat
            .read(cx)
            .active_timeline()
            .map(|t| t.messages().to_vec())
            .unwrap_or_default();
        let (start, end_old, end_new) = changed_range(&self.shown, &messages);
        if start != end_old || start != end_new {
            self.timeline.splice(start..end_old, end_new - start);
        }
        self.shown = messages;
        cx.notify();
    }

    /// Opens a conversation as if the user clicked it.
    #[cfg(feature = "demo")]
    pub fn demo_open(&mut self, id: conflux_core::ConversationId, cx: &mut Context<Self>) {
        self.open_conversation(id, cx);
    }

    /// Opens the "verify this device" dialog for the active account.
    #[cfg(feature = "demo")]
    pub fn demo_verify(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.chat.read(cx).active_account.clone() {
            self.security
                .update(cx, |panel, cx| panel.demo_open(id, cx));
        }
    }

    fn open_conversation(&mut self, id: conflux_core::ConversationId, cx: &mut Context<Self>) {
        self.shown.clear();
        self.timeline.reset(0);
        self.chat
            .update(cx, |chat, cx| chat.open_conversation(id, cx));
        self.sync_timeline(cx);
    }

    fn back(&mut self, cx: &mut Context<Self>) {
        self.chat.update(cx, |chat, cx| chat.close_conversation(cx));
        self.shown.clear();
        self.timeline.reset(0);
        cx.notify();
    }

    fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let body = self.composer.read(cx).value().trim().to_string();
        if body.is_empty() {
            return;
        }
        self.chat.update(cx, |chat, _| chat.send_text(body));
        self.composer
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.timeline.scroll_to_end();
    }

    fn join(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let target = self.join_input.read(cx).value().trim().to_string();
        if target.is_empty() {
            return;
        }
        self.chat.update(cx, |chat, _| chat.join(target));
        self.join_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.joining = false;
        cx.notify();
    }

    fn start_adding_account(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.adding_account = true;
        self.login.update(cx, |login, cx| {
            login.reset(window, cx);
            login.can_cancel = true;
        });
        cx.notify();
    }

    // ── panes ──────────────────────────────────────────────────────────────

    fn render_rail(&self, palette: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let chat = self.chat.read(cx);
        let active = chat.active_account.clone();
        let mut rail = div()
            .flex()
            .flex_col()
            .flex_none()
            .items_center()
            .gap_2()
            .py_3()
            .w(px(RAIL_WIDTH))
            .h_full()
            .bg(palette.muted)
            .border_r_1()
            .border_color(palette.border);
        for account in chat.signed_in() {
            let id = account.id.clone();
            let selected = active.as_ref() == Some(&account.id);
            let protocol = account.protocol;
            let ring = palette.primary;
            rail = rail.child(
                Button::new(gpui::ElementId::Name(format!("acct-{}", account.id).into()))
                    .accessibility_label(format!(
                        "{} account {}",
                        protocol.label(),
                        account.user_id
                    ))
                    .relative()
                    .p(px(3.))
                    .rounded_full()
                    .border_2()
                    .border_color(if selected {
                        ring
                    } else {
                        gpui::transparent_black()
                    })
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.confirm_sign_out = false;
                        this.chat
                            .update(cx, |chat, cx| chat.select_account(id.clone(), cx));
                        this.shown.clear();
                        this.timeline.reset(0);
                    }))
                    .child(avatar(&account.user_id, &account.user_id, 40., palette))
                    .child(
                        div()
                            .absolute()
                            .bottom_0()
                            .right_0()
                            .size(px(14.))
                            .rounded_full()
                            .border_2()
                            .border_color(palette.muted)
                            .bg(palette.protocol(protocol)),
                    ),
            );
        }
        rail.child(
            icon_button_in(
                "add-account",
                Icon::Plus,
                22.,
                palette.foreground,
                "Add account",
                palette,
                cx.listener(|this, _, window, cx| this.start_adding_account(window, cx)),
            )
            .size(px(44.))
            .rounded_full()
            .bg(palette.background),
        )
    }

    fn render_sidebar(
        &self,
        palette: &Palette,
        narrow: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let strip = narrow.then(|| self.render_account_strip(palette, cx).into_any_element());
        let chat = self.chat.read(cx);
        let Some(account) = chat.active() else {
            return div().into_any_element();
        };
        let status = match &account.connection {
            Connection::Connecting => "Connecting…".to_owned(),
            Connection::Online if account.status.is_empty() => "Online".to_owned(),
            Connection::Online => account.status.clone(),
            Connection::Offline(reason) => format!("Offline: {reason}"),
        };
        let offline = matches!(account.connection, Connection::Offline(_));
        let count = account.conversations.items().len();
        let sizes = Rc::new(vec![size(px(SIDEBAR_WIDTH), px(CONVERSATION_ROW)); count]);
        let protocol = account.protocol;
        let user_id = account.user_id.clone();
        let entity = cx.entity();
        let security = SecurityPanel::banner(&self.security, account, palette, cx);

        div()
            .flex()
            .flex_col()
            .h_full()
            .when(narrow, |d| d.w_full())
            .when(!narrow, |d| {
                d.w(px(SIDEBAR_WIDTH))
                    .flex_none()
                    .border_r_1()
                    .border_color(palette.border)
            })
            .bg(palette.surface)
            // Header: account and actions.
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_3()
                    .border_b_1()
                    .border_color(palette.border)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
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
                                            .gap_2()
                                            .child(badge(
                                                protocol.label(),
                                                palette.protocol(protocol),
                                                gpui::white(),
                                            ))
                                            .child(
                                                div()
                                                    .truncate()
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(palette.foreground)
                                                    .child(user_id),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .truncate()
                                            .text_xs()
                                            .text_color(if offline {
                                                palette.destructive
                                            } else {
                                                palette.muted_foreground
                                            })
                                            .child(status),
                                    ),
                            )
                            .child(icon_button(
                                "join",
                                Icon::Hash,
                                "Join a room",
                                palette,
                                cx.listener(|this, _, window, cx| {
                                    this.joining = !this.joining;
                                    if this.joining {
                                        this.join_input.update(cx, |s, cx| s.focus(window, cx));
                                    }
                                    cx.notify();
                                }),
                            ))
                            .child(icon_button(
                                "sign-out",
                                Icon::SignOut,
                                "Sign out",
                                palette,
                                cx.listener(|this, _, _, cx| {
                                    this.confirm_sign_out = !this.confirm_sign_out;
                                    cx.notify();
                                }),
                            )),
                    )
                    .children(strip)
                    .children(security)
                    .when(self.confirm_sign_out, |d| {
                        d.child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_2()
                                .p_2()
                                .rounded(px(8.))
                                .bg(palette.destructive.opacity(0.1))
                                .child(
                                    div()
                                        .text_sm()
                                        .text_color(palette.foreground)
                                        .child("Sign out and delete this account's local data?"),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .gap_2()
                                        .child(
                                            button(
                                                "sign-out-cancel",
                                                "Cancel",
                                                ButtonKind::Secondary,
                                                palette,
                                                cx.listener(|this, _, _, cx| {
                                                    this.confirm_sign_out = false;
                                                    cx.notify();
                                                }),
                                            )
                                            .flex_1(),
                                        )
                                        .child(
                                            button(
                                                "sign-out-confirm",
                                                "Sign out",
                                                ButtonKind::Danger,
                                                palette,
                                                cx.listener(|this, _, _, cx| {
                                                    this.confirm_sign_out = false;
                                                    this.shown.clear();
                                                    this.timeline.reset(0);
                                                    this.chat
                                                        .update(cx, |chat, cx| chat.sign_out(cx));
                                                }),
                                            )
                                            .flex_1(),
                                        ),
                                ),
                        )
                    })
                    .when(self.joining, |d| {
                        d.child(
                            div()
                                .flex()
                                .items_end()
                                .gap_2()
                                .child(div().flex_1().child(text_field(
                                    "join-field",
                                    match protocol {
                                        Protocol::Matrix => "Room ID or alias",
                                        Protocol::Xmpp => "Room address",
                                    },
                                    &self.join_input,
                                    palette,
                                    window,
                                    cx,
                                )))
                                .child(button(
                                    "join-submit",
                                    "Join",
                                    ButtonKind::Primary,
                                    palette,
                                    cx.listener(|this, _, window, cx| this.join(window, cx)),
                                )),
                        )
                    }),
            )
            // Conversation list.
            .child(if count == 0 {
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .p_6()
                    .text_sm()
                    .text_color(palette.muted_foreground)
                    .child(if matches!(account.connection, Connection::Online) {
                        "No conversations yet. Join a room with #."
                    } else {
                        "Loading conversations…"
                    })
                    .into_any_element()
            } else {
                v_virtual_list(
                    entity,
                    "conversations",
                    sizes,
                    |this, range, _window, cx| {
                        let palette = Palette::get(cx);
                        range
                            .map(|ix| this.render_conversation_row(ix, &palette, cx))
                            .collect::<Vec<_>>()
                    },
                )
                .flex_1()
                .into_any_element()
            })
            .into_any_element()
    }

    /// Account switcher for the phone layout, where there is no rail.
    fn render_account_strip(&self, palette: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let chat = self.chat.read(cx);
        let active = chat.active_account.clone();
        let mut strip = div().flex().gap_2().items_center();
        for account in chat.signed_in() {
            let id = account.id.clone();
            let selected = active.as_ref() == Some(&account.id);
            strip = strip.child(
                Button::new(gpui::ElementId::Name(
                    format!("strip-{}", account.id).into(),
                ))
                .accessibility_label(account.user_id.clone())
                .rounded_full()
                .border_2()
                .border_color(if selected {
                    palette.primary
                } else {
                    gpui::transparent_black()
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.chat
                        .update(cx, |chat, cx| chat.select_account(id.clone(), cx));
                }))
                .child(avatar(&account.user_id, &account.user_id, 28., palette)),
            );
        }
        strip.child(
            icon_button_in(
                "strip-add",
                Icon::Plus,
                16.,
                palette.foreground,
                "Add account",
                palette,
                cx.listener(|this, _, window, cx| this.start_adding_account(window, cx)),
            )
            .size(px(32.))
            .rounded_full()
            .bg(palette.muted),
        )
    }

    fn render_conversation_row(
        &self,
        ix: usize,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let chat = self.chat.read(cx);
        let Some(account) = chat.active() else {
            return div().into_any_element();
        };
        let Some(conversation) = account.conversations.items().get(ix) else {
            return div().into_any_element();
        };
        let selected = chat.active_conversation.as_ref() == Some(&conversation.id);
        let id = conversation.id.clone();
        let hover = palette.accent;
        let preview =
            conversation
                .last_message
                .clone()
                .unwrap_or_else(|| match conversation.kind {
                    ConversationKind::Direct => conversation.id.0.clone(),
                    ConversationKind::Group => "Group".into(),
                });
        Button::new(gpui::ElementId::Name(
            format!("conv-{}", conversation.id).into(),
        ))
        .accessibility_label(conversation.name.clone())
        .flex()
        .items_center()
        .gap_3()
        .h(px(CONVERSATION_ROW))
        .px_3()
        .w_full()
        .cursor_pointer()
        .when(selected, |d| d.bg(palette.accent))
        .hover(move |s| s.bg(hover))
        .on_click(cx.listener(move |this, _, _, cx| this.open_conversation(id.clone(), cx)))
        .child(avatar(&conversation.id.0, &conversation.name, 40., palette))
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
                                .flex_1()
                                .truncate()
                                .line_height(px(22.))
                                .font_weight(if conversation.unread > 0 {
                                    FontWeight::BOLD
                                } else {
                                    FontWeight::MEDIUM
                                })
                                .text_color(palette.foreground)
                                .child(conversation.name.clone()),
                        )
                        .when(conversation.encrypted, |d| {
                            d.child(icon(Icon::Lock, 12., palette.muted_foreground))
                        }),
                )
                .child(
                    div()
                        .truncate()
                        .text_sm()
                        .line_height(px(20.))
                        .text_color(palette.muted_foreground)
                        .child(preview),
                ),
        )
        .when(conversation.unread > 0, |d| {
            d.child(badge(
                conversation.unread.min(999).to_string(),
                palette.primary,
                palette.primary_foreground,
            ))
        })
        .into_any_element()
    }

    fn render_chat(
        &self,
        palette: &Palette,
        narrow: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let send_hover = palette.primary.opacity(0.85);
        let chat = self.chat.read(cx);
        let Some(account) = chat.active() else {
            return self
                .render_placeholder(palette, "Add an account to start chatting.")
                .into_any_element();
        };
        let Some(conversation) = chat
            .active_conversation
            .as_ref()
            .and_then(|id| account.conversations.get(id))
            .cloned()
        else {
            return self
                .render_placeholder(palette, "Select a conversation.")
                .into_any_element();
        };
        let timeline = account.timelines.get(&conversation.id);
        let loading = timeline.is_some_and(|t| t.loading_older);
        let at_start = timeline.is_some_and(|t| t.at_start);
        let empty = timeline.is_none_or(|t| t.is_empty());
        let keyboard = self.hooks.keyboard_height();

        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .h_full()
            .bg(palette.background)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .h(px(56.))
                    .px_3()
                    .flex_none()
                    .border_b_1()
                    .border_color(palette.border)
                    .when(narrow, |d| {
                        d.child(icon_button(
                            "back",
                            Icon::Back,
                            "Back",
                            palette,
                            cx.listener(|this, _, _, cx| this.back(cx)),
                        ))
                    })
                    .child(avatar(&conversation.id.0, &conversation.name, 32., palette))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .truncate()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette.foreground)
                                    .child(conversation.name.clone()),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_xs()
                                    .text_color(palette.muted_foreground)
                                    .child(conversation.id.0.clone()),
                            ),
                    ),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(
                        list(
                            self.timeline.clone(),
                            cx.processor(|this, ix: usize, _window, cx| {
                                this.render_message(ix, cx)
                            }),
                        )
                        .size_full()
                        .px_3(),
                    )
                    .when(loading || empty, |d| {
                        let note = if loading {
                            "Loading history…"
                        } else if at_start {
                            "No messages yet."
                        } else {
                            "Loading…"
                        };
                        d.child(
                            div()
                                .absolute()
                                .top_2()
                                .left_0()
                                .right_0()
                                .flex()
                                .justify_center()
                                .child(
                                    div()
                                        .px_3()
                                        .py_1()
                                        .rounded_full()
                                        .bg(palette.muted)
                                        .text_xs()
                                        .text_color(palette.muted_foreground)
                                        .child(note),
                                ),
                        )
                    }),
            )
            .child(
                div()
                    .flex()
                    .items_end()
                    .gap_2()
                    .p_3()
                    .pb(px(12. + keyboard))
                    .flex_none()
                    .border_t_1()
                    .border_color(palette.border)
                    .child(composer_field(&self.composer, palette, window, cx))
                    .child(
                        icon_button_in(
                            "send",
                            Icon::Send,
                            18.,
                            palette.primary_foreground,
                            "Send",
                            palette,
                            cx.listener(|this, _, window, cx| this.send(window, cx)),
                        )
                        .size(px(40.))
                        .rounded_full()
                        .bg(palette.primary)
                        .hover(move |s| s.bg(send_hover)),
                    ),
            )
            .into_any_element()
    }

    fn render_message(&self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let palette = Palette::get(cx);
        let Some(message) = self.shown.get(ix) else {
            return div().into_any_element();
        };
        let previous = ix.checked_sub(1).and_then(|i| self.shown.get(i));
        let continued = previous.is_some_and(|p| {
            p.sender_id == message.sender_id
                && message.timestamp_ms - p.timestamp_ms < GROUP_WINDOW_MS
        });
        let new_day = previous.is_none_or(|p| day(p.timestamp_ms) != day(message.timestamp_ms));
        let own = message.own;
        let (bubble_bg, bubble_fg) = if own {
            (palette.primary, palette.primary_foreground)
        } else {
            (palette.bubble(), palette.foreground)
        };
        let italic = matches!(
            message.kind,
            MessageKind::Undecryptable | MessageKind::Redacted | MessageKind::Unsupported
        );
        let body = match message.kind {
            MessageKind::Emote => format!("* {} {}", message.sender_name, message.body),
            _ => message.body.clone(),
        };
        let mut meta = format_time(message.timestamp_ms);
        if message.edited {
            meta.push_str(" · edited");
        }
        match message.state {
            MessageState::Sending => meta.push_str(" · sending"),
            MessageState::Failed => meta.push_str(" · failed"),
            MessageState::Sent => {}
        }

        div()
            .flex()
            .flex_col()
            .w_full()
            .pt(px(if continued && !new_day { 2. } else { 10. }))
            .when(new_day, |d| {
                d.child(
                    div()
                        .flex()
                        .justify_center()
                        .py_2()
                        .text_xs()
                        .text_color(palette.muted_foreground)
                        .child(format_day(message.timestamp_ms)),
                )
            })
            .when((!continued || new_day) && !own, |d| {
                d.child(
                    div()
                        .px_1()
                        .pb(px(2.))
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.sender(&message.sender_id))
                        .child(message.sender_name.clone()),
                )
            })
            .child(
                div().flex().w_full().when(own, |d| d.justify_end()).child(
                    div()
                        .id(gpui::ElementId::Name(format!("msg-{}", message.id).into()))
                        .flex()
                        .flex_col()
                        .max_w(relative(0.8))
                        .px_3()
                        .py_2()
                        .rounded(px(14.))
                        .bg(bubble_bg)
                        .text_color(bubble_fg)
                        .when(message.state == MessageState::Failed, |d| {
                            d.border_1().border_color(palette.destructive)
                        })
                        .child(
                            div()
                                .text_sm()
                                .when(italic, |d| d.italic().opacity(0.8))
                                .when(message.kind == MessageKind::Notice, |d| d.opacity(0.85))
                                .child(body),
                        )
                        .child(
                            div()
                                .flex()
                                .justify_end()
                                .items_center()
                                .gap_1()
                                .text_xs()
                                .opacity(0.7)
                                .when(message.encrypted, |d| {
                                    d.child(icon(Icon::Lock, 11., bubble_fg))
                                })
                                .child(meta),
                        ),
                ),
            )
            .into_any_element()
    }

    fn render_placeholder(&self, palette: &Palette, text: &'static str) -> impl IntoElement {
        div()
            .flex_1()
            .h_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(palette.background)
            .text_color(palette.muted_foreground)
            .child(text)
    }

    /// The error banner. It floats over the content, so it keeps clear of
    /// the status bar itself, and wraps to the window's width.
    fn render_error(
        &self,
        palette: &Palette,
        insets: crate::Insets,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        let error = self.chat.read(cx).error.clone()?;
        Some(
            div()
                .absolute()
                .top(px(insets.top + 12.))
                .left(px(insets.left))
                .right(px(insets.right))
                .flex()
                .justify_center()
                .px_3()
                .child(
                    div()
                        .id("error-banner")
                        .flex()
                        .items_center()
                        .gap_3()
                        .w_full()
                        .max_w(px(560.))
                        .px_4()
                        .py_2()
                        .rounded(px(10.))
                        .bg(palette.destructive)
                        .text_color(palette.destructive_foreground)
                        .text_sm()
                        .shadow_md()
                        .child(div().flex_1().min_w_0().child(error))
                        .child(
                            div()
                                .id("error-dismiss")
                                .flex_none()
                                .p_1()
                                .cursor_pointer()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.chat.update(cx, |chat, cx| chat.dismiss_error(cx));
                                }))
                                .child(icon(Icon::Close, 16., palette.destructive_foreground)),
                        ),
                ),
        )
    }
}

impl Render for ConfluxApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::get(cx);
        let insets = self.hooks.safe_area();
        let width = window.viewport_size().width;
        let narrow = width < Pixels::from(WIDE_LAYOUT);
        let chat = self.chat.read(cx);
        let has_accounts = chat.signed_in().next().is_some();
        let conversation_open = chat.active_conversation.is_some();

        let content = if !has_accounts || self.adding_account {
            // Shrink the login area above the soft keyboard so the focused
            // field stays visible; the form itself scrolls if still too tall.
            div()
                .size_full()
                .pb(px(self.hooks.keyboard_height()))
                .child(self.login.clone())
                .into_any_element()
        } else if narrow {
            if conversation_open {
                self.render_chat(&palette, true, window, cx)
                    .into_any_element()
            } else {
                self.render_sidebar(&palette, true, window, cx)
                    .into_any_element()
            }
        } else {
            div()
                .flex()
                .size_full()
                .child(self.render_rail(&palette, cx))
                .child(self.render_sidebar(&palette, false, window, cx))
                .child(self.render_chat(&palette, false, window, cx))
                .into_any_element()
        };

        div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(palette.background)
            .text_color(palette.foreground)
            .pt(px(insets.top))
            .pb(px(insets.bottom))
            .pl(px(insets.left))
            .pr(px(insets.right))
            .child(div().flex_1().min_h_0().child(content))
            .when(has_accounts, |d| d.child(self.security.clone()))
            .children(self.render_error(&palette, insets, cx))
    }
}

/// The range that differs between two message lists: returns
/// `(start, old_end, new_end)` where `old[start..old_end]` was replaced by
/// `new[start..new_end]`.
pub fn changed_range(old: &[Message], new: &[Message]) -> (usize, usize, usize) {
    let prefix = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let max_suffix = old.len().min(new.len()) - prefix;
    let suffix = old
        .iter()
        .rev()
        .zip(new.iter().rev())
        .take(max_suffix)
        .take_while(|(a, b)| a == b)
        .count();
    (prefix, old.len() - suffix, new.len() - suffix)
}

fn local(ms: i64) -> Option<chrono::DateTime<Local>> {
    Local.timestamp_millis_opt(ms).single()
}

fn day(ms: i64) -> Option<(i32, u32)> {
    local(ms).map(|t| (t.year(), t.ordinal()))
}

fn format_time(ms: i64) -> String {
    local(ms)
        .map(|t| t.format("%H:%M").to_string())
        .unwrap_or_default()
}

fn format_day(ms: i64) -> String {
    let Some(t) = local(ms) else {
        return String::new();
    };
    let today = Local::now();
    if (t.year(), t.ordinal()) == (today.year(), today.ordinal()) {
        "Today".into()
    } else if t.year() == today.year() {
        t.format("%A, %B %-d").to_string()
    } else {
        t.format("%B %-d, %Y").to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(id: &str) -> Message {
        Message::text(id, "s", id, 0)
    }

    #[test]
    fn changed_range_finds_prepend_append_and_edit() {
        let old = vec![m("a"), m("b")];
        assert_eq!(changed_range(&old, &[m("x"), m("a"), m("b")]), (0, 0, 1));
        assert_eq!(changed_range(&old, &[m("a"), m("b"), m("c")]), (2, 2, 3));
        let mut edited = m("b");
        edited.body = "changed".into();
        assert_eq!(changed_range(&old, &[m("a"), edited]), (1, 2, 2));
        assert_eq!(changed_range(&old, &old), (2, 2, 2));
        assert_eq!(changed_range(&[], &[m("a")]), (0, 0, 1));
        assert_eq!(changed_range(&[m("a"), m("a")], &[m("a")]), (1, 2, 1));
    }
}
