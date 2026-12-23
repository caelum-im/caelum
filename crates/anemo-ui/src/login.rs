//! The sign-in form for a new Matrix or XMPP account.

use std::sync::Arc;

use crate::zoom::px;
use anemo_core::{LoginRequest, Protocol, SignInCode, SignInQr};
use gpui::{
    AnyElement, AppContext as _, Context, Entity, FontWeight, Image, ImageFormat,
    InteractiveElement as _, IntoElement, ParentElement as _, Render,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window, div, img,
    prelude::FluentBuilder as _,
};
use gpui_base::input::{InputEvent, InputState};

use crate::PlatformHooks;
use crate::icons::Icon;
use crate::motion::HoverFadeExt as _;
use crate::state::{ChatEvent, ChatState};
use crate::theme::{Palette, Type as _};
use crate::widgets::{
    ButtonKind, button, icon_button_in, icon_label_button, selectable, target_size, text_field,
    text_field_with,
};

/// A browser can reach an XMPP server only over WebSocket or BOSH, never
/// a host and port, and finds them through the server's host-meta.
#[cfg(not(target_family = "wasm"))]
const XMPP_HOST_PLACEHOLDER: &str = "host[:port] or xmpps://, wss://, https:// URL";
#[cfg(target_family = "wasm")]
const XMPP_HOST_PLACEHOLDER: &str = "wss:// or https:// (BOSH) URL";
#[cfg(not(target_family = "wasm"))]
const XMPP_HOST_HINT: &str = "Only needed when your server's DNS doesn't name its host.";
#[cfg(target_family = "wasm")]
const XMPP_HOST_HINT: &str = "Only needed when your server doesn't publish its address.";

/// Signing in on the server's own page: elsewhere in the browser, and in
/// the browser in a new tab, which it may block as a pop-up.
#[cfg(not(target_family = "wasm"))]
mod browser_sign_in {
    pub const BUTTON: &str = "Continue in the browser";
    pub const HINT: &str = "Use your browser for single sign-on.";
    pub const WAIT_TITLE: &str = "Continue in your browser";
    pub const WAIT_TEXT: &str = "Sign in on your homeserver's page, which opened in your \
                                 browser. Anemo carries on once you are done.";
}
#[cfg(target_family = "wasm")]
mod browser_sign_in {
    pub const BUTTON: &str = "Sign in on the server's page";
    pub const HINT: &str = "Opens in a new tab, for single sign-on.";
    pub const WAIT_TITLE: &str = "Continue in the new tab";
    pub const WAIT_TEXT: &str = "Sign in on your homeserver's page, in the tab that opened. \
                                 If the browser blocked it, open it again. Anemo carries \
                                 on once you are done.";
}

/// How the user signs in.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Way {
    /// With the password typed into the form.
    Password,
    /// On the homeserver's page, in this device's browser.
    Browser,
    /// With a code entered on another device.
    Code,
    /// With a QR code shown here, which a signed-in device scans.
    Qr,
}

/// Anemo's mark: a Matrix and an XMPP speech bubble.
const LOGO: &[u8] = include_bytes!("../assets/logo.svg");

pub struct LoginView {
    chat: Entity<ChatState>,
    protocol: Protocol,
    user: Entity<InputState>,
    server: Entity<InputState>,
    password: Entity<InputState>,
    /// A registration token, for servers that ask one to create accounts.
    token: Entity<InputState>,
    /// The form creates a Matrix account rather than signing in.
    register: bool,
    pub pending: bool,
    /// Signing in with a QR code, scanned here or shown.
    qr_login: bool,
    /// Where that stands when it is shown here.
    qr_step: Option<SignInQr>,
    /// The digits the device that scanned it shows.
    digits: Entity<InputState>,
    /// The sign-in page open in the browser, while the backend waits for it.
    browser_url: Option<String>,
    /// The code to enter on another device, while the backend waits for it.
    code: Option<SignInCode>,
    hooks: PlatformHooks,
    error: Option<String>,
    /// Whether the server field shows when it is not needed.
    show_server: bool,
    /// Whether the password shows as typed rather than as dots.
    password_shown: bool,
    logo: Arc<Image>,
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
        let token =
            cx.new(|cx| InputState::new(window, cx).placeholder("Only if your server asks"));

        let digits = cx.new(|cx| InputState::new(window, cx).placeholder("00"));

        hooks.bind_input(&digits, crate::ime::Field::Secret, window, cx);
        hooks.bind_input(&user, crate::ime::Field::Address, window, cx);
        hooks.bind_input(&server, crate::ime::Field::Address, window, cx);
        hooks.bind_input(&password, crate::ime::Field::Secret, window, cx);
        hooks.bind_input(&token, crate::ime::Field::Secret, window, cx);

        let mut subscriptions =
            vec![
                cx.subscribe(&chat, |this, _, event: &ChatEvent, cx| match event {
                    ChatEvent::LoginFailed(reason) => {
                        this.pending = false;
                        this.qr_login = false;
                        this.qr_step = None;
                        this.browser_url = None;
                        this.code = None;
                        this.error = Some(reason.clone());
                        cx.notify();
                    }
                    ChatEvent::LoginSucceeded(_) => {
                        this.pending = false;
                        this.qr_login = false;
                        this.qr_step = None;
                        this.browser_url = None;
                        this.code = None;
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
                    ChatEvent::SignInCode(code) => {
                        if this.pending {
                            this.code = Some(code.clone());
                            cx.notify();
                        }
                    }
                    ChatEvent::SignInQr(step) => {
                        if this.pending {
                            this.qr_step = Some(step.clone());
                            cx.notify();
                        }
                    }
                    ChatEvent::TimelineChanged(..)
                    | ChatEvent::PreviewChanged(..)
                    | ChatEvent::LinkPreviewChanged(..)
                    | ChatEvent::Notify(..)
                    | ChatEvent::DismissNotification(..)
                    | ChatEvent::PushKey(..)
                    | ChatEvent::Arriving(..)
                    | ChatEvent::Saved(..)
                    | ChatEvent::SaveFailed(..) => {}
                }),
            ];
        subscriptions.push(cx.observe(&chat, |this, _, cx| {
            if this.qr_login {
                cx.notify();
            }
        }));
        subscriptions.push(
            cx.subscribe(&digits, |this, _, event: &InputEvent, cx| match event {
                InputEvent::PressEnter { .. } => this.send_digits(cx),
                InputEvent::Change => cx.notify(),
                _ => {}
            }),
        );
        for input in [&user, &server, &password, &token] {
            subscriptions.push(cx.subscribe_in(
                input,
                window,
                |this, _, event: &InputEvent, window, cx| {
                    match event {
                        InputEvent::PressEnter { .. } => this.submit(window, cx),
                        // Whether the server is needed follows what is typed.
                        InputEvent::Change => cx.notify(),
                        _ => {}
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
            token,
            register: false,
            pending: false,
            qr_login: false,
            qr_step: None,
            digits,
            browser_url: None,
            code: None,
            hooks,
            error: None,
            show_server: false,
            password_shown: false,
            logo: Arc::new(Image::from_bytes(ImageFormat::Svg, LOGO.to_vec())),
            can_cancel: false,
            cancelled: false,
            _subscriptions: subscriptions,
        };
        this.set_protocol(Protocol::Matrix, window, cx);
        this
    }

    /// Clears the form for adding another account.
    pub fn reset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for input in [&self.user, &self.password, &self.token, &self.digits] {
            input.update(cx, |s, cx| s.set_value("", window, cx));
        }
        self.register = false;
        self.error = None;
        self.pending = false;
        self.qr_login = false;
        self.qr_step = None;
        self.browser_url = None;
        self.code = None;
        self.cancelled = false;
        self.password_shown = false;
        self.password
            .update(cx, |input, cx| input.set_masked(true, window, cx));
        cx.notify();
    }

    /// Stops a sign-in in progress and returns to the form.
    pub fn cancel_pending(&mut self, cx: &mut Context<Self>) {
        if self.pending {
            self.chat.update(cx, |chat, cx| chat.cancel_sign_in(cx));
        }
        self.pending = false;
        self.qr_login = false;
        self.qr_step = None;
        self.browser_url = None;
        self.code = None;
        cx.notify();
    }

    fn set_protocol(&mut self, protocol: Protocol, window: &mut Window, cx: &mut Context<Self>) {
        self.protocol = protocol;
        self.show_server = false;
        let (user, server) = match protocol {
            Protocol::Matrix => ("@you:matrix.org", "matrix.org"),
            Protocol::Xmpp => ("you@example.org", XMPP_HOST_PLACEHOLDER),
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

    /// Two digits, once they are typed.
    fn typed_digits(&self, cx: &gpui::App) -> Option<u8> {
        let typed = self.digits.read(cx).value();
        let typed = typed.trim();
        (typed.len() == 2 && typed.bytes().all(|b| b.is_ascii_digit()))
            .then(|| typed.parse().ok())
            .flatten()
    }

    fn send_digits(&mut self, cx: &mut Context<Self>) {
        if self.qr_step != Some(SignInQr::EnterDigits) {
            return;
        }
        if let Some(digits) = self.typed_digits(cx) {
            self.chat.update(cx, |chat, _| chat.sign_in_digits(digits));
        }
    }

    fn submit(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.sign_in(Way::Password, cx);
    }

    /// Signs in with the password, on the homeserver's web page, with a
    /// code entered on another device, or with a QR code scanned there.
    fn sign_in(&mut self, way: Way, cx: &mut Context<Self>) {
        if self.pending {
            return;
        }
        let user = self.user.read(cx).value().trim().to_string();
        let server = self.server.read(cx).value().trim().to_string();
        let password = self.password.read(cx).value().to_string();
        // Away from the form, the server's page asks who the user is.
        let browser = way != Way::Password;
        if browser && user.is_empty() && server.is_empty() {
            self.error = Some("Enter your full user ID, or your homeserver.".into());
            self.show_server = true;
            cx.notify();
            return;
        }
        if !browser && (user.is_empty() || password.is_empty()) {
            self.error = Some(if self.register {
                "Choose a user name and a password.".into()
            } else {
                "Enter your user name and password.".into()
            });
            cx.notify();
            return;
        }
        if self.register
            && self.protocol.capabilities().bare_user_names
            && !browser
            && server.is_empty()
            && !user.contains(':')
        {
            self.error = Some("Enter the homeserver to create the account on.".into());
            self.show_server = true;
            cx.notify();
            return;
        }
        let token = self.token.read(cx).value().trim().to_string();
        let request = LoginRequest {
            protocol: self.protocol,
            user,
            server,
            password: if browser { String::new() } else { password },
            browser: way == Way::Browser,
            code: way == Way::Code,
            qr: way == Way::Qr,
            register: self.register,
            token: (self.register
                && self.protocol.capabilities().registration_tokens
                && !token.is_empty())
            .then_some(token),
        };
        self.pending = true;
        self.qr_login = way == Way::Qr;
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
            let (text, body, digits) = match self.qr_step.clone() {
                Some(SignInQr::Show { width, modules }) => (
                    "On the device where you’re signed in, choose to sign in a new device by \
                     scanning a code: in Anemo, under “Encryption and recovery” in the account’s menu."
                        .into(),
                    Some(crate::security::qr_code(width, modules)),
                    false,
                ),
                Some(SignInQr::EnterDigits) => (
                    "Enter the two digits the other device shows now. Cancel if you didn’t scan \
                     the code yourself."
                        .into(),
                    Some(
                        text_field(
                            "login-digits",
                            "Two-digit code",
                            &self.digits,
                            &palette,
                            window,
                            cx,
                        )
                        .into_any_element(),
                    ),
                    true,
                ),
                Some(SignInQr::Waiting) | None => (status, None, false),
            };
            return div()
                .id("login-qr-wait")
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
                                .text_color(palette.foreground)
                                .child(div().t_heading().child("Sign in with a QR code"))
                                .child(div().t_small().child(text))
                                .children(body)
                                .child(
                                    div()
                                        .flex()
                                        .gap_2()
                                        .child(
                                            button(
                                                "qr-login-cancel",
                                                "Cancel",
                                                ButtonKind::Outline,
                                                &palette,
                                                cx.listener(|this, _, _, cx| {
                                                    this.cancel_pending(cx)
                                                }),
                                            )
                                            .h(target_size(40.))
                                            .flex_1(),
                                        )
                                        .when(digits, |d| {
                                            d.child(
                                                button(
                                                    "qr-login-digits",
                                                    "Continue",
                                                    ButtonKind::Primary,
                                                    &palette,
                                                    cx.listener(|this, _, _, cx| {
                                                        this.send_digits(cx)
                                                    }),
                                                )
                                                .disabled(self.typed_digits(cx).is_none())
                                                .h(target_size(40.))
                                                .flex_1(),
                                            )
                                        }),
                                ),
                        ),
                )
                .into_any_element();
        }
        if let Some(url) = self.browser_url.clone() {
            return self.render_browser_wait(url, &palette, cx);
        }
        if let Some(code) = self.code.clone() {
            return self.render_code_wait(code, &palette, cx);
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
        let user_text = self.user.read(cx).value().trim().to_owned();
        let server_text = self.server.read(cx).value().trim().to_owned();
        // A Matrix user name without its server needs the homeserver; with a
        // full ID, and on XMPP, the server is found from the address.
        let bare_name = protocol.capabilities().bare_user_names
            && !user_text.is_empty()
            && !user_text.contains(':');
        let show_server = bare_name || self.show_server || !server_text.is_empty();
        let (server_label, server_hint) = match protocol {
            Protocol::Matrix => (
                "Homeserver",
                (!bare_name).then_some("Only needed when your ID doesn't find it."),
            ),
            Protocol::Xmpp => ("Connect to host", Some(XMPP_HOST_HINT)),
        };
        let register = self.register;
        let user_label = match protocol {
            Protocol::Matrix if register => "User name",
            Protocol::Matrix => "User ID",
            Protocol::Xmpp => "Address (JID)",
        };
        let masked = !self.password_shown;
        let eye = icon_button_in(
            "login-reveal",
            if masked { Icon::Eye } else { Icon::EyeOff },
            16.,
            palette.muted_foreground,
            if masked {
                "Show the password"
            } else {
                "Hide the password"
            },
            &palette,
            cx.listener(|this, _, window, cx| {
                this.password_shown = !this.password_shown;
                let masked = !this.password_shown;
                this.password
                    .update(cx, |input, cx| input.set_masked(masked, window, cx));
                cx.notify();
            }),
        )
        .size(px(32.))
        .into_any_element();
        let link = |id: &'static str, label: &'static str| {
            let hover = palette.accent;
            crate::widgets::Button::new(id)
                .accessibility_label(label)
                .self_start()
                // The words on the labels' edge, and the hover fill past it.
                .ml(px(-4.))
                .px_1()
                .h(target_size(28.))
                .rounded(px(6.))
                .t_small()
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette.brand)
                .cursor_pointer()
                .hover_fade(gpui::transparent_black(), hover)
                .child(label)
        };
        let other_ways = protocol.capabilities().browser_sign_in;
        let divider = |palette: &Palette| {
            div()
                .flex()
                .items_center()
                .gap_3()
                .child(div().flex_1().h(px(1.)).bg(palette.border))
                .child(
                    div()
                        .t_meta()
                        .text_color(palette.muted_foreground)
                        .child("or"),
                )
                .child(div().flex_1().h(px(1.)).bg(palette.border))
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
                                    .child(img(self.logo.clone()).size(px(48.)).mb_3())
                                    .child(div().t_heading().text_color(palette.foreground).child(
                                        match (register, protocol) {
                                            (true, Protocol::Matrix) => "Create a Matrix account",
                                            (true, Protocol::Xmpp) => "Create an XMPP account",
                                            (false, _) => "Sign in to Anemo",
                                        },
                                    ))
                                    .child(
                                        div().t_small().text_color(palette.muted_foreground).child(
                                            match (register, protocol) {
                                                (true, Protocol::Matrix) => {
                                                    "Choose a user name and a password on a \
                                                     homeserver that lets people sign up."
                                                }
                                                (true, Protocol::Xmpp) => {
                                                    "Choose an address and a password on a \
                                                     server that lets apps create accounts."
                                                }
                                                (false, _) => "Add a Matrix or XMPP account.",
                                            },
                                        ),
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
                            .when(show_server, |d| {
                                d.child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap_1()
                                        .child(text_field(
                                            "login-server",
                                            server_label,
                                            &self.server,
                                            &palette,
                                            window,
                                            cx,
                                        ))
                                        .when_some(server_hint, |d, hint| {
                                            d.child(
                                                div()
                                                    .t_meta()
                                                    .text_color(palette.muted_foreground)
                                                    .child(hint),
                                            )
                                        }),
                                )
                            })
                            .child(text_field_with(
                                "login-password",
                                "Password",
                                &self.password,
                                Some(eye),
                                false,
                                &palette,
                                window,
                                cx,
                            ))
                            .when(
                                register && protocol.capabilities().registration_tokens,
                                |d| {
                                    d.child(text_field(
                                        "login-token",
                                        "Registration token",
                                        &self.token,
                                        &palette,
                                        window,
                                        cx,
                                    ))
                                },
                            )
                            .when(!show_server, |d| {
                                d.child(
                                    link(
                                        "login-show-server",
                                        match protocol {
                                            Protocol::Matrix => "Use another homeserver",
                                            Protocol::Xmpp => "Connect to a specific host",
                                        },
                                    )
                                    // Evenly between the field and the
                                    // buttons.
                                    .my(px(-8.))
                                    .on_click(cx.listener(
                                        |this, _, window, cx| {
                                            this.show_server = true;
                                            this.server.update(cx, |s, cx| s.focus(window, cx));
                                            cx.notify();
                                        },
                                    )),
                                )
                            })
                            .when_some(self.error.clone(), |d, error| {
                                d.child(
                                    selectable(
                                        "login-error",
                                        crate::errors::readable(&error).into_owned(),
                                    )
                                    .p_3()
                                    .rounded(px(8.))
                                    .bg(palette.destructive.opacity(0.12))
                                    .text_color(palette.destructive)
                                    .t_small(),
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
                                                ButtonKind::Outline,
                                                &palette,
                                                cx.listener(|this, _, _, cx| {
                                                    this.cancel_pending(cx);
                                                    this.cancelled = true;
                                                    cx.notify();
                                                }),
                                            )
                                            .h(target_size(40.))
                                            .flex_1(),
                                        )
                                    })
                                    .child(
                                        button(
                                            "login-submit",
                                            match (self.pending, register) {
                                                (true, true) => "Creating…",
                                                (true, false) => "Signing in…",
                                                (false, true) => "Create account",
                                                (false, false) => "Sign in",
                                            },
                                            ButtonKind::Primary,
                                            &palette,
                                            cx.listener(|this, _, window, cx| {
                                                this.submit(window, cx)
                                            }),
                                        )
                                        .disabled(self.pending)
                                        .h(target_size(40.))
                                        .flex_1(),
                                    ),
                            )
                            .when(other_ways, |d| {
                                d.child(divider(&palette))
                                    .child(
                                        icon_label_button(
                                            "login-browser",
                                            Icon::Globe,
                                            if register {
                                                "Create it on the server's page"
                                            } else {
                                                browser_sign_in::BUTTON
                                            },
                                            ButtonKind::Outline,
                                            &palette,
                                            cx.listener(|this, _, _, cx| {
                                                this.sign_in(Way::Browser, cx)
                                            }),
                                        )
                                        .h(target_size(40.))
                                        .disabled(self.pending),
                                    )
                                    .child(
                                        // Close under the button it explains.
                                        div()
                                            .mt(px(-12.))
                                            .t_meta()
                                            .text_color(palette.muted_foreground)
                                            .child(if register {
                                                "For servers that make accounts on their own \
                                                 site, or with single sign-on."
                                            } else {
                                                browser_sign_in::HINT
                                            }),
                                    )
                                    // A web page is a browser already.
                                    .when(!register && !cfg!(target_family = "wasm"), |d| {
                                        d.child(
                                            icon_label_button(
                                                "login-code",
                                                Icon::MonitorSmartphone,
                                                "Use a browser on another device",
                                                ButtonKind::Outline,
                                                &palette,
                                                cx.listener(|this, _, _, cx| {
                                                    this.sign_in(Way::Code, cx)
                                                }),
                                            )
                                            .h(target_size(40.))
                                            .disabled(self.pending),
                                        )
                                    })
                                    .when(!register, |d| {
                                        d.child(
                                            icon_label_button(
                                                "login-show-qr",
                                                Icon::QrCode,
                                                "Show a QR code to scan",
                                                ButtonKind::Outline,
                                                &palette,
                                                cx.listener(|this, _, window, cx| {
                                                    this.digits.update(cx, |input, cx| {
                                                        input.set_value("", window, cx)
                                                    });
                                                    this.sign_in(Way::Qr, cx)
                                                }),
                                            )
                                            .h(target_size(40.))
                                            .disabled(self.pending),
                                        )
                                    })
                                    .when(self.chat.read(cx).can_scan_qr() && !register, |d| {
                                        d.child(
                                            icon_label_button(
                                                "login-qr",
                                                Icon::QrCode,
                                                "Scan a QR code",
                                                ButtonKind::Outline,
                                                &palette,
                                                cx.listener(|this, _, _, cx| this.scan_login(cx)),
                                            )
                                            .h(target_size(40.))
                                            .disabled(self.pending),
                                        )
                                    })
                            })
                            .child(
                                link(
                                    "login-register",
                                    if register {
                                        "I already have an account"
                                    } else {
                                        "Create an account"
                                    },
                                )
                                .on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.register = !this.register;
                                        this.error = None;
                                        cx.notify();
                                    },
                                )),
                            ),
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
                                    .t_heading()
                                    .text_color(palette.foreground)
                                    .child(browser_sign_in::WAIT_TITLE),
                            )
                            .child(
                                div()
                                    .t_small()
                                    .text_color(palette.foreground)
                                    .child(browser_sign_in::WAIT_TEXT),
                            )
                            .child(
                                selectable("login-url", url)
                                    .t_meta()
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
                                            ButtonKind::Outline,
                                            palette,
                                            cx.listener(|this, _, _, cx| this.cancel_pending(cx)),
                                        )
                                        .h(target_size(40.))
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
                                        .h(target_size(40.))
                                        .flex_1(),
                                    ),
                            ),
                    ),
            )
            .into_any_element()
    }

    /// While the user approves this device on another one: the page to
    /// open there, the code to enter, and a QR code that leads to both.
    fn render_code_wait(
        &self,
        code: SignInCode,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let open_url = code.url.clone();
        let mono = gpui_base::Theme::global(cx).tokens.typography.mono.clone();
        div()
            .id("login-code-wait")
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
                            .text_color(palette.foreground)
                            .child(div().t_heading().child("Sign in on another device"))
                            .child(div().t_small().child(
                                "On a phone or computer, open this page, sign in there and \
                                 enter the code. Anemo carries on once you approve it.",
                            ))
                            .child(
                                selectable("login-code-url", code.url)
                                    .t_small()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.brand),
                            )
                            .child(
                                selectable("login-code", code.code)
                                    .py_3()
                                    .rounded(px(8.))
                                    .bg(palette.muted)
                                    .flex()
                                    .justify_center()
                                    .font_family(mono)
                                    .text_2xl()
                                    .font_weight(FontWeight::SEMIBOLD),
                            )
                            .when_some(code.qr, |d, (width, modules)| {
                                d.child(
                                    div()
                                        .t_small()
                                        .text_color(palette.muted_foreground)
                                        .child("Or scan this with the other device’s camera."),
                                )
                                .child(crate::security::qr_code(width, modules))
                            })
                            .child(
                                div()
                                    .flex()
                                    .gap_2()
                                    .child(
                                        button(
                                            "login-code-cancel",
                                            "Cancel",
                                            ButtonKind::Outline,
                                            palette,
                                            cx.listener(|this, _, _, cx| this.cancel_pending(cx)),
                                        )
                                        .h(target_size(40.))
                                        .flex_1(),
                                    )
                                    .child(
                                        button(
                                            "login-code-open",
                                            "Open it here",
                                            ButtonKind::Outline,
                                            palette,
                                            cx.listener(move |this, _, _, cx| {
                                                this.hooks.open_url(&open_url, cx)
                                            }),
                                        )
                                        .h(target_size(40.))
                                        .flex_1(),
                                    ),
                            ),
                    ),
            )
            .into_any_element()
    }
}
