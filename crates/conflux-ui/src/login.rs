//! The sign-in form for a new Matrix or XMPP account.

use conflux_core::{LoginRequest, Protocol};
use gpui::{
    AnyElement, AppContext as _, Context, Entity, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _, Subscription, Window,
    div, prelude::FluentBuilder as _, px,
};
use gpui_base::input::{InputEvent, InputState};

use crate::PlatformHooks;
use crate::state::{ChatEvent, ChatState};
use crate::theme::Palette;
use crate::widgets::{ButtonKind, button, selectable, text_field};

pub struct LoginView {
    chat: Entity<ChatState>,
    protocol: Protocol,
    user: Entity<InputState>,
    server: Entity<InputState>,
    password: Entity<InputState>,
    pub pending: bool,
    qr_login: bool,
    /// The sign-in page open in the browser, while the backend waits for it.
    browser_url: Option<String>,
    hooks: PlatformHooks,
    error: Option<String>,
    /// Whether a "Cancel" button is shown (accounts already exist).
    pub can_cancel: bool,
    pub cancelled: bool,
    _subscriptions: Vec<Subscription>,
}

impl LoginView {
    pub fn new(
        chat: Entity<ChatState>,
        hooks: PlatformHooks,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let user = cx.new(|cx| InputState::new(window, cx));
        let server = cx.new(|cx| InputState::new(window, cx));
        let password = cx.new(|cx| InputState::new(window, cx).masked(true));

        hooks.bind_input(&user, crate::ime::Field::Address, window, cx);
        hooks.bind_input(&server, crate::ime::Field::Address, window, cx);
        hooks.bind_input(&password, crate::ime::Field::Secret, window, cx);

        let mut subscriptions =
            vec![
                cx.subscribe(&chat, |this, _, event: &ChatEvent, cx| match event {
                    ChatEvent::LoginFailed(reason) => {
                        this.pending = false;
                        this.qr_login = false;
                        this.browser_url = None;
                        this.error = Some(reason.clone());
                        cx.notify();
                    }
                    ChatEvent::LoginSucceeded(_) => {
                        this.pending = false;
                        this.qr_login = false;
                        this.browser_url = None;
                        this.error = None;
                        cx.notify();
                    }
                    ChatEvent::ContinueInBrowser(url) => {
                        if this.pending {
                            this.hooks.open_url(url, cx);
                            this.browser_url = Some(url.clone());
                            cx.notify();
                        }
                    }
                    ChatEvent::TimelineChanged(..)
                    | ChatEvent::PreviewChanged(..)
                    | ChatEvent::LinkPreviewChanged(..)
                    | ChatEvent::Notify(..)
                    | ChatEvent::DismissNotification(..)
                    | ChatEvent::PushKey(..)
                    | ChatEvent::Saved(..)
                    | ChatEvent::SaveFailed(..) => {}
                }),
            ];
        subscriptions.push(cx.observe(&chat, |this, _, cx| {
            if this.qr_login {
                cx.notify();
            }
        }));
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
            qr_login: false,
            browser_url: None,
            hooks,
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
        self.qr_login = false;
        self.browser_url = None;
        self.cancelled = false;
        cx.notify();
    }

    /// Stops a sign-in in progress and returns to the form.
    pub fn cancel_pending(&mut self, cx: &mut Context<Self>) {
        if self.pending {
            self.chat.update(cx, |chat, cx| chat.cancel_sign_in(cx));
        }
        self.pending = false;
        self.qr_login = false;
        self.browser_url = None;
        cx.notify();
    }

    fn set_protocol(&mut self, protocol: Protocol, window: &mut Window, cx: &mut Context<Self>) {
        self.protocol = protocol;
        let (user, server) = match protocol {
            Protocol::Matrix => (
                "@you:matrix.org or you",
                "matrix.org (optional with a full ID)",
            ),
            Protocol::Xmpp => ("you@example.org", "Host[:port] or xmpps://host[:port]"),
        };
        self.user
            .update(cx, |s, cx| s.set_placeholder(user, window, cx));
        self.server
            .update(cx, |s, cx| s.set_placeholder(server, window, cx));
        self.password
            .update(cx, |s, cx| s.set_placeholder("Password", window, cx));
        cx.notify();
    }

    fn scan_login(&mut self, cx: &mut Context<Self>) {
        if self.pending {
            return;
        }
        let Some(scanner) = &self.hooks.qr_scanner else {
            return;
        };
        self.error = None;
        if let Err(error) = (scanner.open)() {
            self.error = Some(error);
            cx.notify();
            return;
        }
        self.pending = true;
        let scanned = scanner.scanned.clone();
        cx.spawn(async move |this, cx| {
            let code = scanned.recv().await.ok().flatten();
            let _ = this.update(cx, |this, cx| {
                if !this.pending {
                    return;
                }
                if let Some(code) = code {
                    this.qr_login = true;
                    this.chat
                        .update(cx, |chat, cx| chat.sign_in_with_qr(code, cx));
                } else {
                    this.pending = false;
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn submit(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.sign_in(false, cx);
    }

    /// Signs in with the password, or on the homeserver's web page.
    fn sign_in(&mut self, browser: bool, cx: &mut Context<Self>) {
        if self.pending {
            return;
        }
        let user = self.user.read(cx).value().trim().to_string();
        let server = self.server.read(cx).value().trim().to_string();
        let password = self.password.read(cx).value().to_string();
        if browser && user.is_empty() && server.is_empty() {
            self.error = Some("Enter your homeserver, or your full user ID.".into());
            cx.notify();
            return;
        }
        if !browser && (user.is_empty() || password.is_empty()) {
            self.error = Some("Enter your user name and password.".into());
            cx.notify();
            return;
        }
        let request = LoginRequest {
            protocol: self.protocol,
            user,
            server,
            password: if browser { String::new() } else { password },
            browser,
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
        if self.qr_login {
            let status = self
                .chat
                .read(cx)
                .accounts
                .iter()
                .find(|a| a.signing_in)
                .map(|a| a.status.clone())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "Connecting to the other device…".into());
            return div()
                .size_full()
                .bg(palette.background)
                .p_6()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_4()
                .text_color(palette.foreground)
                .child(
                    div()
                        .text_xl()
                        .font_weight(FontWeight::BOLD)
                        .child("Sign in with a QR code"),
                )
                .child(div().max_w(px(360.)).text_center().child(status))
                .child(button(
                    "qr-login-cancel",
                    "Cancel",
                    ButtonKind::Secondary,
                    &palette,
                    cx.listener(|this, _, _, cx| this.cancel_pending(cx)),
                ))
                .into_any_element();
        }
        if let Some(url) = self.browser_url.clone() {
            return self.render_browser_wait(url, &palette, cx);
        }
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
                                    selectable("login-error", error)
                                        .p_3()
                                        .rounded(px(8.))
                                        .bg(palette.destructive.opacity(0.12))
                                        .text_color(palette.destructive)
                                        .text_sm(),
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
                                                    this.cancel_pending(cx);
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
                            )
                            .when(
                                protocol == Protocol::Matrix && self.hooks.qr_scanner.is_some(),
                                |d| {
                                    d.child(
                                        button(
                                            "login-qr",
                                            "Sign in with a QR code",
                                            ButtonKind::Secondary,
                                            &palette,
                                            cx.listener(|this, _, _, cx| this.scan_login(cx)),
                                        )
                                        .disabled(self.pending),
                                    )
                                },
                            )
                            .when(protocol == Protocol::Matrix, |d| {
                                d.child(
                                    button(
                                        "login-browser",
                                        "Sign in with the browser",
                                        ButtonKind::Ghost,
                                        &palette,
                                        cx.listener(|this, _, _, cx| this.sign_in(true, cx)),
                                    )
                                    .disabled(self.pending),
                                )
                            }),
                    ),
            )
            .into_any_element()
    }
}

impl LoginView {
    /// While the user signs in on the homeserver's page in the browser.
    fn render_browser_wait(
        &self,
        url: String,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let open_url = url.clone();
        div()
            .id("login-browser-wait")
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
                                    .text_xl()
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(palette.foreground)
                                    .child("Continue in your browser"),
                            )
                            .child(div().text_sm().text_color(palette.foreground).child(
                                "Sign in on your homeserver's page, which opened in \
                                         your browser. Conflux carries on once you are done.",
                            ))
                            .child(
                                selectable("login-url", url)
                                    .text_xs()
                                    .text_color(palette.muted_foreground)
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap(),
                            )
                            .child(
                                div()
                                    .flex()
                                    .gap_2()
                                    .child(
                                        button(
                                            "login-browser-cancel",
                                            "Cancel",
                                            ButtonKind::Secondary,
                                            palette,
                                            cx.listener(|this, _, _, cx| this.cancel_pending(cx)),
                                        )
                                        .flex_1(),
                                    )
                                    .child(
                                        button(
                                            "login-browser-open",
                                            "Open the page again",
                                            ButtonKind::Primary,
                                            palette,
                                            cx.listener(move |this, _, _, cx| {
                                                this.hooks.open_url(&open_url, cx)
                                            }),
                                        )
                                        .flex_1(),
                                    ),
                            ),
                    ),
            )
            .into_any_element()
    }
}
