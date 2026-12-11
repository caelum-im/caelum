//! The sign-in form for a new Matrix or XMPP account.

use conflux_core::{LoginRequest, Protocol};
use gpui::{
    AppContext as _, Context, Entity, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _, Subscription, Window,
    div, prelude::FluentBuilder as _, px,
};
use gpui_base::input::{InputEvent, InputState};

use crate::state::{ChatEvent, ChatState};
use crate::theme::Palette;
use crate::widgets::{ButtonKind, button, text_field};

pub struct LoginView {
    chat: Entity<ChatState>,
    protocol: Protocol,
    user: Entity<InputState>,
    server: Entity<InputState>,
    password: Entity<InputState>,
    pending: bool,
    error: Option<String>,
    /// Whether a "Cancel" button is shown (accounts already exist).
    pub can_cancel: bool,
    pub cancelled: bool,
    _subscriptions: Vec<Subscription>,
}

impl LoginView {
    pub fn new(chat: Entity<ChatState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let user = cx.new(|cx| InputState::new(window, cx));
        let server = cx.new(|cx| InputState::new(window, cx));
        let password = cx.new(|cx| InputState::new(window, cx).masked(true));

        let mut subscriptions =
            vec![
                cx.subscribe(&chat, |this, _, event: &ChatEvent, cx| match event {
                    ChatEvent::LoginFailed(reason) => {
                        this.pending = false;
                        this.error = Some(reason.clone());
                        cx.notify();
                    }
                    ChatEvent::LoginSucceeded(_) => {
                        this.pending = false;
                        this.error = None;
                        cx.notify();
                    }
                    ChatEvent::TimelineChanged(..) | ChatEvent::PreviewChanged(..) => {}
                }),
            ];
        for input in [&user, &server, &password] {
            subscriptions.push(cx.subscribe_in(
                input,
                window,
                |this, _, event: &InputEvent, window, cx| {
                    if let InputEvent::PressEnter { .. } = event {
                        this.submit(window, cx);
                    }
                },
            ));
        }
        let mut this = Self {
            chat,
            protocol: Protocol::Matrix,
            user,
            server,
            password,
            pending: false,
            error: None,
            can_cancel: false,
            cancelled: false,
            _subscriptions: subscriptions,
        };
        this.set_protocol(Protocol::Matrix, window, cx);
        this
    }

    /// Clears the form for adding another account.
    pub fn reset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for input in [&self.user, &self.password] {
            input.update(cx, |s, cx| s.set_value("", window, cx));
        }
        self.error = None;
        self.pending = false;
        self.cancelled = false;
        cx.notify();
    }

    fn set_protocol(&mut self, protocol: Protocol, window: &mut Window, cx: &mut Context<Self>) {
        self.protocol = protocol;
        let (user, server) = match protocol {
            Protocol::Matrix => (
                "@you:matrix.org or you",
                "matrix.org (optional with a full ID)",
            ),
            Protocol::Xmpp => ("you@example.org", "Host[:port] (optional)"),
        };
        self.user
            .update(cx, |s, cx| s.set_placeholder(user, window, cx));
        self.server
            .update(cx, |s, cx| s.set_placeholder(server, window, cx));
        self.password
            .update(cx, |s, cx| s.set_placeholder("Password", window, cx));
        cx.notify();
    }

    fn submit(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.pending {
            return;
        }
        let user = self.user.read(cx).value().trim().to_string();
        let password = self.password.read(cx).value().to_string();
        if user.is_empty() || password.is_empty() {
            self.error = Some("Enter your user name and password.".into());
            cx.notify();
            return;
        }
        let request = LoginRequest {
            protocol: self.protocol,
            user,
            server: self.server.read(cx).value().trim().to_string(),
            password,
        };
        self.pending = true;
        self.error = None;
        self.chat.update(cx, |chat, cx| chat.sign_in(request, cx));
        cx.notify();
    }
}

impl Render for LoginView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::get(cx);
        let protocol = self.protocol;
        let tab = |id: &'static str, p: Protocol, cx: &mut Context<Self>| {
            let selected = protocol == p;
            button(
                id,
                p.label(),
                if selected {
                    ButtonKind::Primary
                } else {
                    ButtonKind::Ghost
                },
                &palette,
                cx.listener(move |this, _, window, cx| this.set_protocol(p, window, cx)),
            )
            .selected(selected)
            .flex_1()
        };
        let server_label = match protocol {
            Protocol::Matrix => "Homeserver",
            Protocol::Xmpp => "Server",
        };
        let user_label = match protocol {
            Protocol::Matrix => "User ID",
            Protocol::Xmpp => "JID",
        };

        div()
            .id("login-scroll")
            .size_full()
            .overflow_y_scroll()
            .bg(palette.background)
            .child(
                div()
                    .min_h_full()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .p_4()
                    .child(
                        div()
                            .w_full()
                            .max_w(px(400.))
                            .flex()
                            .flex_col()
                            .gap_4()
                            .p_6()
                            .rounded(px(16.))
                            .border_1()
                            .border_color(palette.border)
                            .bg(palette.surface)
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_xl()
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(palette.foreground)
                                            .child("Sign in to Conflux"),
                                    )
                                    .child(
                                        div()
                                            .text_sm()
                                            .text_color(palette.muted_foreground)
                                            .child("Add a Matrix or XMPP account."),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .gap_1()
                                    .p_1()
                                    .rounded(px(10.))
                                    .bg(palette.muted)
                                    .child(tab("proto-matrix", Protocol::Matrix, cx))
                                    .child(tab("proto-xmpp", Protocol::Xmpp, cx)),
                            )
                            .child(text_field(
                                "login-user",
                                user_label,
                                &self.user,
                                &palette,
                                window,
                                cx,
                            ))
                            .child(text_field(
                                "login-server",
                                server_label,
                                &self.server,
                                &palette,
                                window,
                                cx,
                            ))
                            .child(text_field(
                                "login-password",
                                "Password",
                                &self.password,
                                &palette,
                                window,
                                cx,
                            ))
                            .when_some(self.error.clone(), |d, error| {
                                d.child(
                                    div()
                                        .p_3()
                                        .rounded(px(8.))
                                        .bg(palette.destructive.opacity(0.12))
                                        .text_color(palette.destructive)
                                        .text_sm()
                                        .child(error),
                                )
                            })
                            .child(
                                div()
                                    .flex()
                                    .gap_2()
                                    .when(self.can_cancel, |d| {
                                        d.child(
                                            button(
                                                "login-cancel",
                                                "Cancel",
                                                ButtonKind::Secondary,
                                                &palette,
                                                cx.listener(|this, _, _, cx| {
                                                    this.cancelled = true;
                                                    cx.notify();
                                                }),
                                            )
                                            .flex_1(),
                                        )
                                    })
                                    .child(
                                        button(
                                            "login-submit",
                                            if self.pending {
                                                "Signing in…"
                                            } else {
                                                "Sign in"
                                            },
                                            ButtonKind::Primary,
                                            &palette,
                                            cx.listener(|this, _, window, cx| {
                                                this.submit(window, cx)
                                            }),
                                        )
                                        .disabled(self.pending)
                                        .flex_1(),
                                    ),
                            ),
                    ),
            )
    }
}
