// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Encryption setup: the sidebar banner that asks to verify this device or
//! set up recovery, and the dialogs for recovery keys, resetting a lost
//! one, and verification by emoji or QR code.

use std::time::Duration;

use crate::layout::Edge as _;
use crate::zoom::px;
use caelum_core::{
    AccountId, DeviceTrust, EncryptionStatus, GrantAction, LoginGrant, RecoveryStatus,
    VerificationPeer, VerificationStage,
};
use gpui::{
    AnyElement, AppContext as _, Bounds, ClipboardItem, Context, Entity, FontWeight,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString, Styled as _,
    Window, canvas, div, fill, point, prelude::FluentBuilder as _, size,
};
use gpui_base::input::{InputEvent, InputState};

use crate::PlatformHooks;
use crate::icons::{Icon, icon};
use crate::state::{Account, ChatState, RecoveryTask};
use crate::theme::{Palette, Type as _};
use crate::widgets::{
    ButtonKind, button, icon_label_button, target_size, text_field, text_field_with,
};

pub struct SecurityPanel {
    chat: Entity<ChatState>,
    hooks: PlatformHooks,
    key_input: Entity<InputState>,
    check_input: Entity<InputState>,
    password_input: Entity<InputState>,
    /// The passphrase chosen for recovery, twice.
    passphrase_inputs: [Entity<InputState>; 2],
    /// Why that passphrase won't do.
    passphrase_problem: Option<&'static str>,
    /// The key about to show comes with a passphrase the user chose.
    chose_passphrase: bool,
    /// The account whose "verify this device" dialog is open.
    open: Option<AccountId>,
    copied: bool,
    /// The dialog asks whether to reset a lost recovery key.
    confirm_reset: bool,
    /// The dialog asks how to set up recovery.
    setting_up: bool,
    /// The approval page last opened for a reset, so it opens once.
    approval_opened: Option<String>,
    /// The reset was asking for the password at the last change.
    asked_password: bool,
    /// The dialog last shown, drawn again while it fades away.
    last_shown: Option<Shown>,
    /// The window is too narrow for three buttons beside each other.
    narrow: bool,
    _subscriptions: Vec<gpui::Subscription>,
}

/// Which dialog is up, with what it shows.
#[derive(Clone)]
enum Shown {
    Verification {
        account: AccountId,
        stage: VerificationStage,
        peer: VerificationPeer,
    },
    NewKey {
        account: AccountId,
        key: String,
    },
    Unlock {
        account: AccountId,
        recovery: RecoveryTask,
        encryption: Option<EncryptionStatus>,
    },
}

/// What the banner for an account asks the user to do.
#[derive(Clone, Copy, PartialEq)]
enum Ask {
    Verify,
    FinishRecovery,
    SetUpRecovery,
}

fn ask(account: &Account) -> Option<Ask> {
    let status = account.encryption?;
    match (status.device, status.recovery) {
        (DeviceTrust::Unverified, _) => Some(Ask::Verify),
        (DeviceTrust::Verified, RecoveryStatus::Incomplete) => Some(Ask::FinishRecovery),
        (DeviceTrust::Verified, RecoveryStatus::Disabled) => Some(Ask::SetUpRecovery),
        _ => None,
    }
}

impl SecurityPanel {
    pub fn new(
        chat: Entity<ChatState>,
        hooks: PlatformHooks,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let key_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("EsTx xxxx xxxx … or your passphrase")
        });
        let check_input = cx.new(|cx| InputState::new(window, cx).placeholder("00"));
        let password_input = cx.new(|cx| InputState::new(window, cx).masked(true));
        let passphrase_inputs = ["Optional", ""]
            .map(|hint| cx.new(|cx| InputState::new(window, cx).masked(true).placeholder(hint)));
        let [passphrase, repeat] = &passphrase_inputs;
        for input in [
            &key_input,
            &check_input,
            &password_input,
            passphrase,
            repeat,
        ] {
            hooks.bind_input(input, crate::ime::Field::Secret, window, cx);
        }
        let mut subscriptions = vec![
            cx.observe_in(&chat, window, |this, chat, window, cx| {
                let chat = chat.read(cx);
                // A reset waiting for approval opens its page in the browser.
                let url = chat.accounts.iter().find_map(|a| match &a.recovery {
                    RecoveryTask::ResetApproval(url) => Some(url.clone()),
                    _ => None,
                });
                let asks_password = this
                    .open
                    .as_ref()
                    .and_then(|id| chat.account(id))
                    .is_some_and(|a| matches!(a.recovery, RecoveryTask::ResetPassword { .. }));
                if let Some(url) = url
                    && this.approval_opened.as_ref() != Some(&url)
                {
                    this.hooks.open_url(&url, cx);
                    this.approval_opened = Some(url);
                }
                // Each request for the password, a refused one's included,
                // starts with an empty field ready to type in.
                if asks_password && !this.asked_password {
                    this.password_input.update(cx, |input, cx| {
                        input.set_value("", window, cx);
                        input.focus(window, cx);
                    });
                }
                this.asked_password = asks_password;
                cx.notify();
            }),
            cx.subscribe(&check_input, |this, _, event: &InputEvent, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    this.check_grant(cx);
                }
                cx.notify();
            }),
            cx.subscribe(&key_input, |this, _, event: &InputEvent, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    this.unlock(cx);
                }
            }),
            cx.subscribe(&password_input, |this, _, event: &InputEvent, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    this.send_password(cx);
                }
            }),
        ];
        for input in &passphrase_inputs {
            subscriptions.push(cx.subscribe(input, |this, _, event: &InputEvent, cx| {
                match event {
                    InputEvent::PressEnter { .. } if this.setting_up => this.set_up(cx),
                    InputEvent::PressEnter { .. } => this.reset(cx),
                    // The second field shows once the first has something.
                    InputEvent::Change => {
                        this.passphrase_problem = None;
                        cx.notify();
                    }
                    _ => {}
                }
            }));
        }
        Self {
            chat,
            hooks,
            key_input,
            check_input,
            password_input,
            passphrase_inputs,
            passphrase_problem: None,
            chose_passphrase: false,
            setting_up: false,
            open: None,
            last_shown: None,
            narrow: false,
            copied: false,
            confirm_reset: false,
            approval_opened: None,
            asked_password: false,
            _subscriptions: subscriptions,
        }
    }

    /// Opens the camera to scan a code another device shows, and hands it
    /// to `scanned` with `account`.
    fn scan_qr(
        &mut self,
        account: &AccountId,
        then: fn(&mut ChatState, &AccountId, Vec<u8>, &mut Context<ChatState>),
        cx: &mut Context<Self>,
    ) {
        let Some(scanner) = &self.hooks.qr_scanner else {
            return;
        };
        match (scanner.open)() {
            Ok(()) => {
                let scanned = scanner.scanned.clone();
                let account = account.clone();
                cx.spawn(async move |this, cx| {
                    if let Ok(Some(code)) = scanned.recv().await {
                        let _ = this.update(cx, |this, cx| {
                            this.chat
                                .update(cx, |chat, cx| then(chat, &account, code, cx));
                        });
                    }
                })
                .detach();
            }
            Err(e) => self.chat.update(cx, |chat, cx| {
                chat.error = Some(e);
                cx.notify();
            }),
        }
    }

    /// The banner for the sidebar, if this account needs attention.
    pub fn banner(
        this: &Entity<Self>,
        account: &Account,
        palette: &Palette,
        cx: &gpui::App,
    ) -> Option<AnyElement> {
        let ask = ask(account)?;
        let id = account.id.clone();
        let (text, action): (SharedString, &'static str) = match (ask, &account.recovery) {
            (Ask::SetUpRecovery, RecoveryTask::Enabling) => ("Setting up recovery…".into(), ""),
            (Ask::SetUpRecovery, RecoveryTask::Failed(reason)) if this.read(cx).open.is_none() => {
                (format!("Recovery setup failed: {reason}").into(), "Retry")
            }
            (Ask::Verify, _) => (
                "Verify this device to read your encrypted history.".into(),
                "Verify",
            ),
            (Ask::FinishRecovery, _) => (
                "Enter your recovery key to finish setting up encryption here.".into(),
                "Enter key",
            ),
            (Ask::SetUpRecovery, _) => (
                "Set up recovery so a new device can read your encrypted messages.".into(),
                "Set up",
            ),
        };
        let panel = this.clone();
        Some(
            // The sidebar is narrow: the action goes under the words rather
            // than squeezing them beside it.
            div()
                .flex()
                .items_start()
                .gap_3()
                .p_3()
                .rounded(px(10.))
                .bg(palette.brand_wash)
                .child(
                    icon(
                        match ask {
                            Ask::SetUpRecovery => Icon::KeyRound,
                            _ => Icon::ShieldCheck,
                        },
                        18.,
                        palette.brand,
                    )
                    .flex_none(),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .items_start()
                        .gap_2()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .w_full()
                                .t_small()
                                .text_color(palette.foreground)
                                .child(text),
                        )
                        .when(!action.is_empty(), |d| {
                            d.child(
                                button(
                                    "security-banner",
                                    action,
                                    ButtonKind::Primary,
                                    palette,
                                    move |_, window, cx| {
                                        panel.update(cx, |panel, cx| {
                                            panel.act(ask, &id, window, cx)
                                        });
                                    },
                                )
                                .h(target_size(32.))
                                .px_3(),
                            )
                        }),
                )
                .into_any_element(),
        )
    }

    fn act(&mut self, ask: Ask, account: &AccountId, window: &mut Window, cx: &mut Context<Self>) {
        match ask {
            Ask::SetUpRecovery => {
                self.open(account, window, cx);
                self.ask_set_up(window, cx);
            }
            Ask::Verify | Ask::FinishRecovery => self.open(account, window, cx),
        }
        cx.notify();
    }

    /// Opens the dialog for `account`: verifying this device, or managing
    /// its encryption once it is verified.
    pub(crate) fn is_open(&self) -> bool {
        self.open.is_some()
    }

    pub fn open(&mut self, account: &AccountId, window: &mut Window, cx: &mut Context<Self>) {
        self.open = Some(account.clone());
        self.confirm_reset = false;
        self.setting_up = false;
        self.key_input.update(cx, |input, cx| {
            input.set_value("", window, cx);
            input.focus(window, cx);
        });
        self.chat
            .update(cx, |chat, cx| chat.clear_recovery(account, cx));
        cx.notify();
    }

    #[cfg(any(test, feature = "demo"))]
    pub fn demo_open(&mut self, account: AccountId, cx: &mut Context<Self>) {
        self.open = Some(account);
        cx.notify();
    }

    fn unlock(&mut self, cx: &mut Context<Self>) {
        let Some(account) = self.open.clone() else {
            return;
        };
        let key = self.key_input.read(cx).value().trim().to_owned();
        if key.is_empty() {
            return;
        }
        self.chat
            .update(cx, |chat, cx| chat.recover(&account, key, cx));
    }

    /// Asks how to set up recovery.
    fn ask_set_up(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.setting_up = true;
        self.clear_passphrase(window, cx);
        self.passphrase_inputs[0].update(cx, |input, cx| input.focus(window, cx));
    }

    /// Asks whether to replace the lost recovery key.
    fn ask_reset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.confirm_reset = true;
        self.clear_passphrase(window, cx);
    }

    fn clear_passphrase(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.passphrase_problem = None;
        for input in &self.passphrase_inputs {
            input.update(cx, |input, cx| input.set_value("", window, cx));
        }
        cx.notify();
    }

    /// The passphrase typed for recovery, if any, once it will do. Says why
    /// not otherwise.
    fn passphrase(&mut self, cx: &mut Context<Self>) -> Option<Option<String>> {
        let [passphrase, repeat] =
            [0, 1].map(|i| self.passphrase_inputs[i].read(cx).value().trim().to_owned());
        self.passphrase_problem = recovery_passphrase_problem(&passphrase, &repeat);
        cx.notify();
        if self.passphrase_problem.is_some() {
            return None;
        }
        self.chose_passphrase = !passphrase.is_empty();
        Some(self.chose_passphrase.then_some(passphrase))
    }

    fn set_up(&mut self, cx: &mut Context<Self>) {
        let Some(account) = self.open.clone() else {
            return;
        };
        let Some(passphrase) = self.passphrase(cx) else {
            return;
        };
        // Closing clears the recovery task, so it goes first.
        self.close(cx);
        self.chat.update(cx, |chat, cx| {
            chat.enable_recovery(&account, passphrase, cx)
        });
    }

    /// Starts resetting the lost recovery key.
    fn reset(&mut self, cx: &mut Context<Self>) {
        let Some(account) = self.open.clone() else {
            return;
        };
        let Some(passphrase) = self.passphrase(cx) else {
            return;
        };
        self.confirm_reset = false;
        self.chat.update(cx, |chat, cx| {
            chat.reset_recovery(&account, None, passphrase, cx)
        });
    }

    /// The fields to choose a passphrase for recovery in.
    fn render_passphrase(
        &self,
        palette: &Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let [passphrase, repeat] = &self.passphrase_inputs;
        let typed = !passphrase.read(cx).value().is_empty();
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(text_field_with(
                "recovery-passphrase",
                "Passphrase",
                passphrase,
                None,
                self.passphrase_problem.is_some(),
                palette,
                window,
                cx,
            ))
            .when(typed, |d| {
                d.child(text_field(
                    "recovery-passphrase-repeat",
                    "Passphrase again",
                    repeat,
                    palette,
                    window,
                    cx,
                ))
            })
            .children(self.passphrase_problem.map(|problem| {
                div()
                    .mt(px(-4.))
                    .t_small()
                    .text_color(palette.destructive)
                    .child(problem)
            }))
            .into_any_element()
    }

    /// Continues the reset with the password it asked for.
    fn send_password(&mut self, cx: &mut Context<Self>) {
        let Some(account) = self.open.clone() else {
            return;
        };
        let password = self.password_input.read(cx).value().to_string();
        if password.is_empty() {
            return;
        }
        self.chat.update(cx, |chat, cx| {
            chat.reset_recovery(&account, Some(password), None, cx)
        });
    }

    /// A running verification wins, then a key to save, then the dialog
    /// the user opened. Back must follow the same order as rendering.
    pub fn dialog_account<'a>(&self, chat: &'a ChatState) -> Option<&'a Account> {
        chat.accounts
            .iter()
            .find(|a| a.verification.is_some())
            .or_else(|| {
                chat.accounts
                    .iter()
                    .find(|a| matches!(a.recovery, RecoveryTask::NewKey(_)))
            })
            .or_else(|| self.open.as_ref().and_then(|id| chat.account(id)))
    }

    pub fn back(&mut self, cx: &mut Context<Self>) {
        let Some(account) = self.dialog_account(self.chat.read(cx)) else {
            return;
        };
        if account.verification.is_some() {
            let id = account.id.clone();
            self.chat
                .update(cx, |chat, cx| chat.close_verification(&id, cx));
            return;
        }
        // Don't interrupt a reset or acknowledge a one-time key on a swipe.
        if matches!(
            account.recovery,
            RecoveryTask::NewKey(_) | RecoveryTask::Resetting
        ) {
            return;
        }
        if self.confirm_reset || self.setting_up {
            self.confirm_reset = false;
            self.setting_up = false;
            cx.notify();
        } else {
            self.close(cx);
        }
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        self.confirm_reset = false;
        self.setting_up = false;
        if let Some(account) = self.open.take() {
            self.chat
                .update(cx, |chat, cx| chat.clear_recovery(&account, cx));
        }
        cx.notify();
    }

    fn render_verification(
        &self,
        account: &AccountId,
        stage: &VerificationStage,
        peer: &VerificationPeer,
        phone: bool,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // Another person, or the user's other device.
        let person = match peer {
            VerificationPeer::User(name) => Some(name.as_str()),
            VerificationPeer::OwnDevice => None,
        };
        let other = match person {
            Some(name) => name.to_owned(),
            None => "the other device".to_owned(),
        };
        let chat = self.chat.clone();
        let id = account.clone();
        let action = move |f: fn(&mut ChatState, &AccountId, &mut Context<ChatState>)| {
            let chat = chat.clone();
            let id = id.clone();
            move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut gpui::App| {
                chat.update(cx, |chat, cx| f(chat, &id, cx));
            }
        };
        let close = action(ChatState::close_verification);
        let scan_button = |kind: ButtonKind| {
            let panel = cx.entity();
            let id = account.clone();
            button(
                "verify-scan",
                "Scan their code",
                kind,
                palette,
                move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut gpui::App| {
                    panel.update(cx, |panel, cx| {
                        panel.scan_qr(&id, ChatState::scanned_qr, cx)
                    });
                },
            )
            .into_any_element()
        };
        let emojis_button = || {
            button(
                "verify-emojis",
                "Compare emojis",
                ButtonKind::Secondary,
                palette,
                action(ChatState::verify_with_emojis),
            )
            .into_any_element()
        };
        let can_scan = self.chat.read(cx).can_scan_qr();
        let cancel_button = |label: &'static str| {
            button(
                "verify-cancel",
                label,
                ButtonKind::Secondary,
                palette,
                action(ChatState::close_verification),
            )
        };
        match stage {
            VerificationStage::Incoming { device } => card(
                palette,
                "Verification request",
                match person {
                    Some(name) => format!(
                        "{name} wants to verify you, so each of you knows the other's messages \
                         really come from them. Accept if you are in touch with {name} now, \
                         in person or on a call."
                    ),
                    None => format!(
                        "“{device}” wants to verify this device. Accept only if you started \
                         this on your other device."
                    ),
                },
                None,
                vec![
                    cancel_button("Decline").into_any_element(),
                    button(
                        "verify-accept",
                        "Accept",
                        ButtonKind::Primary,
                        palette,
                        action(ChatState::accept_verification),
                    )
                    .into_any_element(),
                ],
            ),
            VerificationStage::Waiting => card(
                palette,
                match person {
                    Some(name) => format!("Waiting for {name}"),
                    None => "Waiting for your other device".to_owned(),
                },
                match person {
                    Some(name) => format!(
                        "{name} needs to accept the request in their app. Stay in touch while \
                         you verify, in person or on a call."
                    ),
                    None => "Open a client that is already signed in, such as Element, and \
                             accept the verification request there."
                        .to_owned(),
                },
                None,
                vec![cancel_button("Cancel").into_any_element()],
            ),
            VerificationStage::Starting => card(
                palette,
                "Starting verification…",
                format!("Exchanging keys with {other}."),
                None,
                vec![cancel_button("Cancel").into_any_element()],
            ),
            VerificationStage::Compare { emojis, decimals } => {
                let body = if emojis.is_empty() {
                    div()
                        .flex()
                        .justify_center()
                        .gap_4()
                        .t_code()
                        .font_weight(FontWeight::MEDIUM)
                        .children(decimals.iter().map(|n| div().child(format!("{n:04}"))))
                        .into_any_element()
                } else {
                    div()
                        .flex()
                        .flex_wrap()
                        .justify_center()
                        .gap_3()
                        .children(emojis.iter().map(|emoji| {
                            div()
                                .flex()
                                .flex_col()
                                .items_center()
                                .w(px(64.))
                                // layout: the emoji is a picture
                                .child(div().text_3xl().child(emoji.symbol.clone()))
                                .child(
                                    div()
                                        .t_meta()
                                        .text_center()
                                        .text_color(palette.muted_foreground)
                                        .child(emoji.name.clone()),
                                )
                        }))
                        .into_any_element()
                };
                let chat = self.chat.clone();
                let id = account.clone();
                let confirm = move |matches: bool| {
                    let chat = chat.clone();
                    let id = id.clone();
                    move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut gpui::App| {
                        chat.update(cx, |chat, cx| chat.confirm_verification(&id, matches, cx));
                    }
                };
                card(
                    palette,
                    if emojis.is_empty() {
                        "Compare numbers"
                    } else {
                        "Compare emojis"
                    },
                    match (person, emojis.is_empty()) {
                        (Some(name), true) => {
                            format!("Check that {name} sees the same numbers.")
                        }
                        (Some(name), false) => {
                            format!("Check that {name} sees the same emojis in the same order.")
                        }
                        (None, true) => {
                            "Check that the other device shows the same numbers.".into()
                        }
                        (None, false) => "Check that the other device shows the same emojis in \
                                          the same order."
                            .into(),
                    },
                    Some(body),
                    vec![
                        button(
                            "verify-mismatch",
                            "They don't match",
                            ButtonKind::Danger,
                            palette,
                            confirm(false),
                        )
                        // Narrow, so both answers fit side by side on a phone.
                        .when(phone, |b| b.px_2())
                        .into_any_element(),
                        button(
                            "verify-match",
                            "They match",
                            ButtonKind::Primary,
                            palette,
                            confirm(true),
                        )
                        // Narrow, so both answers fit side by side on a phone.
                        .when(phone, |b| b.px_2())
                        .into_any_element(),
                    ],
                )
            }
            VerificationStage::Confirmed => card(
                palette,
                format!("Waiting for {other}"),
                match person {
                    Some(name) => format!("{name} needs to confirm the match too."),
                    None => "Confirm the match on the other device too.".to_owned(),
                },
                None,
                vec![cancel_button("Cancel").into_any_element()],
            ),
            VerificationStage::ShowQr {
                width,
                modules,
                scan,
            } => {
                let scan = *scan && can_scan;
                let text = match (person, scan) {
                    (Some(name), false) => format!(
                        "Ask {name} to scan this code in their app, or compare emojis instead."
                    ),
                    (Some(name), true) => format!(
                        "Ask {name} to scan this code in their app, scan the code their app \
                         shows, or compare emojis instead."
                    ),
                    (None, false) => "Scan this code with your other device, such as Element \
                                      on your phone, or compare emojis instead."
                        .to_owned(),
                    (None, true) => "Scan this code with your other device, scan the code it \
                                     shows, or compare emojis instead."
                        .to_owned(),
                };
                let mut buttons = vec![cancel_button("Cancel").into_any_element(), emojis_button()];
                if scan {
                    buttons.push(scan_button(ButtonKind::Secondary));
                }
                let stacked = self.narrow && buttons.len() > 2;
                card_with(
                    palette,
                    "Scan this code",
                    text,
                    Some(qr_code(*width, modules.clone())),
                    buttons,
                    stacked,
                )
            }
            VerificationStage::ScanQr => {
                let mut buttons = vec![cancel_button("Cancel").into_any_element(), emojis_button()];
                if can_scan {
                    buttons.push(scan_button(ButtonKind::Primary));
                }
                let stacked = self.narrow && buttons.len() > 2;
                card_with(
                    palette,
                    "Scan their code",
                    match person {
                        Some(name) => format!(
                            "{name}'s app shows a QR code. Scan it with this device's camera, \
                             or compare emojis instead."
                        ),
                        None => "Your other device shows a QR code. Scan it with this device's \
                                 camera, or compare emojis instead."
                            .to_owned(),
                    },
                    None,
                    buttons,
                    stacked,
                )
            }
            VerificationStage::ScannedTheirs => card(
                palette,
                format!("Confirm on {other}"),
                match person {
                    Some(name) => format!(
                        "The code is scanned. {name} needs to confirm in their app that it \
                         shows the scan worked."
                    ),
                    None => "The code is scanned. Confirm on the other device that it shows \
                             the scan worked."
                        .to_owned(),
                },
                None,
                vec![cancel_button("Cancel").into_any_element()],
            ),
            VerificationStage::QrConfirmed => card(
                palette,
                format!("Waiting for {other}"),
                match person {
                    Some(name) => format!("{name}'s device is finishing the verification."),
                    None => "The other device is finishing the verification.".to_owned(),
                },
                None,
                vec![cancel_button("Cancel").into_any_element()],
            ),
            VerificationStage::QrScanned => {
                let chat = self.chat.clone();
                let id = account.clone();
                let confirm = move |scanned: bool| {
                    let chat = chat.clone();
                    let id = id.clone();
                    move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut gpui::App| {
                        chat.update(cx, |chat, cx| chat.confirm_verification(&id, scanned, cx));
                    }
                };
                card(
                    palette,
                    "Code scanned",
                    format!(
                        "Does {other} show that it scanned the code and the verification \
                         succeeded? Answer no if it shows anything else."
                    ),
                    None,
                    vec![
                        button(
                            "verify-qr-no",
                            "No",
                            ButtonKind::Danger,
                            palette,
                            confirm(false),
                        )
                        // Narrow, so both answers fit side by side on a phone.
                        .when(phone, |b| b.px_2())
                        .into_any_element(),
                        button(
                            "verify-qr-yes",
                            "Yes",
                            ButtonKind::Primary,
                            palette,
                            confirm(true),
                        )
                        // Narrow, so both answers fit side by side on a phone.
                        .when(phone, |b| b.px_2())
                        .into_any_element(),
                    ],
                )
            }
            VerificationStage::Done => {
                let panel = cx.entity();
                card(
                    palette,
                    match person {
                        Some(name) => format!("{name} is verified"),
                        None => "Device verified".to_owned(),
                    },
                    match person {
                        Some(name) => {
                            format!(
                                "{} will warn you if {name}'s identity changes from now on.",
                                crate::app_name()
                            )
                        }
                        None => {
                            "Older encrypted messages become readable as their keys arrive.".into()
                        }
                    },
                    None,
                    vec![
                        button(
                            "verify-done",
                            "Done",
                            ButtonKind::Primary,
                            palette,
                            move |event, window, cx| {
                                close(event, window, cx);
                                panel.update(cx, |panel, cx| panel.close(cx));
                            },
                        )
                        .into_any_element(),
                    ],
                )
            }
            VerificationStage::Cancelled(reason) => card(
                palette,
                "Verification stopped",
                reason.clone(),
                None,
                vec![cancel_button("Close").into_any_element()],
            ),
        }
    }

    fn render_new_key(
        &self,
        account: &AccountId,
        key: &str,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let key_box = div()
            .id("recovery-key")
            .p_3()
            .rounded(px(8.))
            .bg(palette.muted)
            .font_family(gpui_base::Theme::global(cx).tokens.typography.mono)
            .text_color(palette.foreground)
            .child(key.to_owned())
            .into_any_element();
        let copy_key = key.to_owned();
        let panel = cx.entity();
        let done_panel = cx.entity();
        let chat = self.chat.clone();
        let id = account.clone();
        card(
            palette,
            "Save your recovery key",
            if self.chose_passphrase {
                "Your passphrase reads your encrypted messages on a new device, and so does \
                 this key if you forget it. Store it somewhere safe, such as a password \
                 manager. It will not be shown again."
            } else {
                "You need this key to read your encrypted messages on a new device. Store it \
                 somewhere safe, such as a password manager. It will not be shown again."
            },
            Some(key_box),
            vec![
                button(
                    "recovery-copy",
                    if self.copied { "Copied" } else { "Copy" },
                    ButtonKind::Secondary,
                    palette,
                    move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(copy_key.clone()));
                        panel.update(cx, |panel, cx| {
                            panel.copied = true;
                            cx.notify();
                        });
                    },
                )
                .into_any_element(),
                button(
                    "recovery-saved",
                    "I saved it",
                    ButtonKind::Primary,
                    palette,
                    move |_, _, cx| {
                        chat.update(cx, |chat, cx| chat.clear_recovery(&id, cx));
                        // A reset from the "verify this device" dialog
                        // ends here too.
                        done_panel.update(cx, |panel, cx| {
                            panel.copied = false;
                            panel.chose_passphrase = false;
                            panel.open = None;
                            cx.notify();
                        });
                    },
                )
                .into_any_element(),
            ],
        )
    }

    fn check_grant(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.open.clone() else { return };
        if !self
            .chat
            .read(cx)
            .account(&id)
            .is_some_and(|a| matches!(a.recovery, RecoveryTask::Grant(LoginGrant::EnterCode)))
        {
            return;
        }
        let value = self.check_input.read(cx).value();
        if value.len() == 2
            && value.bytes().all(|b| b.is_ascii_digit())
            && let Ok(code) = value.parse()
        {
            self.chat.update(cx, |chat, cx| {
                chat.login_grant(&id, GrantAction::Check(code), cx)
            });
        }
    }

    fn render_grant(
        &self,
        id: AccountId,
        stage: LoginGrant,
        palette: &Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let finished = matches!(stage, LoginGrant::Done | LoginGrant::Failed(_));
        let alone = !matches!(stage, LoginGrant::EnterCode | LoginGrant::Approve(_));
        let mut buttons = vec![
            button(
                "grant-close",
                if finished { "Close" } else { "Cancel" },
                ButtonKind::Ghost,
                palette,
                cx.listener(|this, _, _, cx| this.close(cx)),
            )
            // On its own, its words on the dialog's edge.
            .when(alone, |b| b.button_words_at_end())
            .into_any_element(),
        ];
        let mut body = None;
        let text = match stage {
            LoginGrant::Waiting => "Waiting for sign-in…".into(),
            LoginGrant::Show { width, modules } => {
                body = Some(qr_code(width, modules));
                "Scan this code on your new device. Anyone you approve can read your encrypted messages.".into()
            }
            LoginGrant::EnterCode => {
                body = Some(
                    text_field(
                        "grant-code",
                        "Two-digit code",
                        &self.check_input,
                        palette,
                        window,
                        cx,
                    )
                    .into_any_element(),
                );
                let value = self.check_input.read(cx).value();
                buttons.push(
                    button(
                        "grant-check",
                        "Check code",
                        ButtonKind::Primary,
                        palette,
                        cx.listener(|this, _, _, cx| this.check_grant(cx)),
                    )
                    .disabled(value.len() != 2 || !value.bytes().all(|b| b.is_ascii_digit()))
                    .into_any_element(),
                );
                "Enter the two digits shown on your new device. Cancel if you didn’t scan the code yourself.".into()
            }
            LoginGrant::Digits(digits) => {
                body = Some(
                    div()
                        .py_3()
                        .rounded(px(8.))
                        .bg(palette.muted)
                        .flex()
                        .justify_center()
                        .t_code()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.foreground)
                        .child(format!("{digits:02}"))
                        .into_any_element(),
                );
                "Enter these digits on your new device. Anyone you approve can read your encrypted messages.".into()
            }
            LoginGrant::Approve(url) => {
                buttons.push(
                    button(
                        "grant-browser",
                        "Open sign-in page",
                        ButtonKind::Secondary,
                        palette,
                        cx.listener(move |this, _, _, cx| this.hooks.open_url(&url, cx)),
                    )
                    .into_any_element(),
                );
                buttons.push(
                    button(
                        "grant-approve",
                        "I approved it",
                        ButtonKind::Primary,
                        palette,
                        cx.listener(move |this, _, _, cx| {
                            this.chat.update(cx, |chat, cx| {
                                chat.login_grant(&id, GrantAction::Approved, cx)
                            })
                        }),
                    )
                    .into_any_element(),
                );
                "Approve your new device in the browser, with the code it shows if the page asks for one. Then come back to transfer your encryption keys.".into()
            }
            LoginGrant::Transferring => "Transferring encryption keys…".into(),
            LoginGrant::Done => "Your new device is signed in.".into(),
            LoginGrant::Failed(reason) => reason,
        };
        let stacked = self.narrow && buttons.len() > 2;
        card_with(
            palette,
            "Sign in another device",
            text,
            body,
            buttons,
            stacked,
        )
    }

    fn render_unlock(
        &self,
        id: AccountId,
        recovery: RecoveryTask,
        encryption: Option<EncryptionStatus>,
        palette: &Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let verified = encryption.is_some_and(|s| s.device == DeviceTrust::Verified);
        if let RecoveryTask::Grant(stage) = recovery {
            return self.render_grant(id, stage, palette, window, cx);
        }
        match &recovery {
            RecoveryTask::Resetting => {
                return card(
                    palette,
                    "Resetting…",
                    if verified {
                        "Making a new recovery key."
                    } else {
                        "Setting up your encryption again. This takes a moment."
                    },
                    None,
                    Vec::new(),
                );
            }
            RecoveryTask::ResetPassword { retry } => {
                let body = div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(text_field_with(
                        "reset-password",
                        "Password",
                        &self.password_input,
                        None,
                        *retry,
                        palette,
                        window,
                        cx,
                    ))
                    .when(*retry, |d| {
                        d.child(
                            div()
                                .mt(px(-4.))
                                .t_small()
                                .text_color(palette.destructive)
                                .child("That password was not accepted."),
                        )
                    })
                    .into_any_element();
                return card(
                    palette,
                    "Confirm with your password",
                    "Enter your account password to reset your encryption.",
                    Some(body),
                    vec![
                        button(
                            "reset-cancel",
                            "Cancel",
                            ButtonKind::Ghost,
                            palette,
                            cx.listener(|this, _, _, cx| this.close(cx)),
                        )
                        .into_any_element(),
                        button(
                            "reset-continue",
                            "Reset",
                            ButtonKind::Danger,
                            palette,
                            cx.listener(|this, _, _, cx| this.send_password(cx)),
                        )
                        .into_any_element(),
                    ],
                );
            }
            RecoveryTask::ResetApproval(url) => {
                let url = url.clone();
                let hooks = self.hooks.clone();
                return card(
                    palette,
                    "Approve in your browser",
                    "Your account's page opened in the browser. Approve the reset there to go on.",
                    None,
                    vec![
                        button(
                            "reset-approval-cancel",
                            "Cancel",
                            ButtonKind::Ghost,
                            palette,
                            cx.listener(|this, _, _, cx| this.close(cx)),
                        )
                        .into_any_element(),
                        button(
                            "reset-approval-open",
                            "Open again",
                            ButtonKind::Secondary,
                            palette,
                            move |_, _, cx| hooks.open_url(&url, cx),
                        )
                        .into_any_element(),
                    ],
                );
            }
            _ => {}
        }
        if self.setting_up {
            return card(
                palette,
                "Set up recovery",
                "You get a recovery key to save, which lets a new device read your encrypted \
                 messages. You can choose a passphrase that does so too.",
                Some(self.render_passphrase(palette, window, cx)),
                vec![
                    button(
                        "set-up-cancel",
                        "Cancel",
                        ButtonKind::Ghost,
                        palette,
                        cx.listener(|this, _, _, cx| this.close(cx)),
                    )
                    .into_any_element(),
                    button(
                        "set-up-confirm",
                        "Set up",
                        ButtonKind::Primary,
                        palette,
                        cx.listener(|this, _, _, cx| this.set_up(cx)),
                    )
                    .into_any_element(),
                ],
            );
        }
        if self.confirm_reset {
            let (title, text, action, kind) = if verified {
                (
                    "Make a new recovery key?",
                    "Your old recovery key and passphrase stop working. This device keeps your \
                     encryption, so nothing is lost. You can choose a passphrase that works \
                     like the new key.",
                    "Make a new key",
                    ButtonKind::Primary,
                )
            } else {
                (
                    "Reset your encryption?",
                    "Only do this if you have lost your recovery key and have no other \
                     signed-in device. Encrypted messages this device cannot read stay \
                     unreadable, and people who verified you will see that your identity \
                     changed. You get a new recovery key, and can choose a passphrase that \
                     works like it.",
                    "Reset",
                    ButtonKind::Danger,
                )
            };
            return card(
                palette,
                title,
                text,
                Some(self.render_passphrase(palette, window, cx)),
                vec![
                    button(
                        "reset-back",
                        "Back",
                        ButtonKind::Ghost,
                        palette,
                        cx.listener(|this, _, _, cx| {
                            this.confirm_reset = false;
                            cx.notify();
                        }),
                    )
                    .into_any_element(),
                    button(
                        "reset-confirm",
                        action,
                        kind,
                        palette,
                        cx.listener(|this, _, _, cx| this.reset(cx)),
                    )
                    .into_any_element(),
                ],
            );
        }
        if recovery == RecoveryTask::Unlocked {
            return card(
                palette,
                "Device verified",
                "Your recovery key unlocked this device. Older encrypted messages become \
                 readable as their keys download.",
                None,
                vec![
                    button(
                        "unlock-done",
                        "Done",
                        ButtonKind::Primary,
                        palette,
                        cx.listener(|this, _, _, cx| this.close(cx)),
                    )
                    .into_any_element(),
                ],
            );
        }
        let error = match &recovery {
            RecoveryTask::Failed(reason) => Some(reason.clone()),
            _ => None,
        };
        if let Some(status) = encryption.filter(|s| {
            s.device == DeviceTrust::Verified && s.recovery != RecoveryStatus::Incomplete
        }) {
            return self.render_manage(id, status.recovery, error, palette, cx);
        }
        let unlocking = recovery == RecoveryTask::Unlocking;
        let can_use_device = encryption.is_some_and(|s| s.device == DeviceTrust::Unverified);
        let chat = self.chat.clone();
        let invalid = error.is_some();
        let body = div()
            .flex()
            .flex_col()
            .gap_3()
            .child(text_field_with(
                "recovery-key-field",
                "Recovery key or passphrase",
                &self.key_input,
                None,
                invalid,
                palette,
                window,
                cx,
            ))
            .children(error.map(|e| {
                div()
                    .mt(px(-4.))
                    .t_small()
                    .text_color(palette.destructive)
                    .child(e)
            }))
            .child(
                button(
                    "unlock",
                    if unlocking { "Unlocking…" } else { "Unlock" },
                    ButtonKind::Primary,
                    palette,
                    cx.listener(|this, _, _, cx| this.unlock(cx)),
                )
                .h(target_size(40.))
                .disabled(unlocking),
            )
            .when(can_use_device, |d| {
                d.child(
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
                        .child(div().flex_1().h(px(1.)).bg(palette.border)),
                )
                .child(
                    icon_label_button(
                        "verify-with-device",
                        Icon::MonitorSmartphone,
                        "Verify with another device",
                        ButtonKind::Outline,
                        palette,
                        move |_, _, cx| {
                            chat.update(cx, |chat, cx| chat.start_verification(&id, cx));
                        },
                    )
                    .h(target_size(40.)),
                )
            })
            .into_any_element();
        card(
            palette,
            "Verify this device",
            "Encrypted messages can only be read on devices you trust. Enter the recovery key \
             you saved when you set up encryption, or verify with a device that is \
             already signed in, by QR code or emojis.",
            Some(body),
            vec![
                // On the left, away from Cancel: the way out when nothing
                // above works.
                button(
                    "lost-key",
                    "Lost your recovery key?",
                    ButtonKind::Ghost,
                    palette,
                    cx.listener(|this, _, window, cx| this.ask_reset(window, cx)),
                )
                .text_color(palette.brand)
                // Its words, and Cancel's, on the dialog's edges.
                .button_words_at_start()
                .mr_auto()
                .disabled(unlocking)
                .into_any_element(),
                button(
                    "unlock-cancel",
                    "Cancel",
                    ButtonKind::Ghost,
                    palette,
                    cx.listener(|this, _, _, cx| this.close(cx)),
                )
                .button_words_at_end()
                .into_any_element(),
            ],
        )
    }
}

impl SecurityPanel {
    /// The dialog for a verified device: recovery set up or not, and a new
    /// recovery key for one that was lost.
    fn render_manage(
        &self,
        id: AccountId,
        recovery: RecoveryStatus,
        error: Option<String>,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let close = button(
            "manage-close",
            "Close",
            ButtonKind::Ghost,
            palette,
            cx.listener(|this, _, _, cx| this.close(cx)),
        )
        .into_any_element();
        let error = error.map(|e| {
            div()
                .t_small()
                .text_color(palette.destructive)
                .child(e)
                .into_any_element()
        });
        if recovery == RecoveryStatus::Enabled {
            let ways = self.chat.read(cx).account(&id);
            let ways = ways.map(|a| a.grant_ways).unwrap_or_default();
            let scan = ways.scan && self.chat.read(cx).can_scan_qr();
            let error = if ways.show || scan {
                let shown = id.clone();
                Some(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .children(error)
                        .when(ways.show, |d| {
                            d.child(button(
                                "grant-start",
                                "Sign in another device with a QR code",
                                ButtonKind::Secondary,
                                palette,
                                cx.listener(move |this, _, window, cx| {
                                    this.check_input
                                        .update(cx, |input, cx| input.set_value("", window, cx));
                                    this.chat.update(cx, |chat, cx| {
                                        chat.login_grant(&shown, GrantAction::Start, cx)
                                    });
                                }),
                            ))
                        })
                        .when(scan, |d| {
                            d.child(button(
                                "grant-scan",
                                "Scan the code another device shows",
                                ButtonKind::Secondary,
                                palette,
                                cx.listener(move |this, _, _, cx| {
                                    this.scan_qr(
                                        &id,
                                        |chat, id, code, cx| {
                                            chat.login_grant(id, GrantAction::Scanned(code), cx)
                                        },
                                        cx,
                                    )
                                }),
                            ))
                        })
                        .into_any_element(),
                )
            } else {
                error
            };
            return card(
                palette,
                "Encryption",
                "This device is verified, and recovery is set up: your recovery key, or the \
                 passphrase if you chose one, lets a new device read your encrypted messages. \
                 If you lost them, make a new key.",
                error,
                vec![
                    close,
                    button(
                        "manage-new-key",
                        "New recovery key",
                        ButtonKind::Secondary,
                        palette,
                        cx.listener(|this, _, window, cx| this.ask_reset(window, cx)),
                    )
                    .into_any_element(),
                ],
            );
        }
        card(
            palette,
            "Encryption",
            "This device is verified. Set up recovery so a new device can read your \
             encrypted messages.",
            error,
            vec![
                close,
                button(
                    "manage-set-up",
                    "Set up",
                    ButtonKind::Primary,
                    palette,
                    cx.listener(|this, _, window, cx| this.ask_set_up(window, cx)),
                )
                .into_any_element(),
            ],
        )
    }
}

impl Render for SecurityPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::get(cx);
        self.narrow = crate::zoom::viewport_width(window) < 440.;
        let current = self.dialog_account(self.chat.read(cx)).map(|account| {
            let id = account.id.clone();
            if let Some(stage) = account.verification.clone() {
                Shown::Verification {
                    account: id,
                    stage,
                    peer: account.verification_with.clone(),
                }
            } else {
                match account.recovery.clone() {
                    RecoveryTask::NewKey(key) => Shown::NewKey { account: id, key },
                    recovery => Shown::Unlock {
                        account: id,
                        recovery,
                        encryption: account.encryption,
                    },
                }
            }
        });
        let closing = current.is_none();
        let Some(shown) = crate::motion::presence(
            "security-dialog",
            !closing,
            Duration::from_millis(200),
            window,
            cx,
        ) else {
            // Gone: forget it, a one-time recovery key included.
            self.last_shown = None;
            return div().into_any_element();
        };
        if current.is_some() {
            self.last_shown = current;
        }
        let Some(showing) = self.last_shown.clone() else {
            return div().into_any_element();
        };
        let dialog = match showing {
            Shown::Verification {
                account,
                stage,
                peer,
            } => {
                let phone = crate::zoom::viewport_width(window) < crate::app::WIDE_LAYOUT;
                self.render_verification(&account, &stage, &peer, phone, &palette, cx)
            }
            Shown::NewKey { account, key } => self.render_new_key(&account, &key, &palette, cx),
            Shown::Unlock {
                account,
                recovery,
                encryption,
            } => self.render_unlock(account, recovery, encryption, &palette, window, cx),
        };
        let overlay = div()
            .id("security-overlay")
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center();
        self.hooks
            .pad_dialog(overlay, 16.)
            .bg(gpui::black().opacity(0.5 * shown))
            .when(!closing, |d| d.occlude())
            .child(
                div()
                    .relative()
                    .w_full()
                    .flex()
                    .justify_center()
                    .top(px(8. * (1. - shown)))
                    .opacity(shown)
                    .child(dialog)
                    .children(crate::motion::inert(closing)),
            )
            .into_any_element()
    }
}

/// Why `passphrase`, typed again as `repeat`, can't unlock recovery. None is
/// fine: the key does.
fn recovery_passphrase_problem(passphrase: &str, repeat: &str) -> Option<&'static str> {
    if passphrase.is_empty() {
        None
    } else if passphrase.chars().count() < 12 {
        // The server keeps what it unlocks, and could try passphrases.
        Some("Choose at least 12 characters, such as a few words.")
    } else if passphrase != repeat {
        Some("The passphrases do not match.")
    } else {
        None
    }
}

/// A QR code of `width` × `width` modules, dark where `modules` is
/// `true`, black on white with the quiet zone scanners need around it.
pub(crate) fn qr_code(width: usize, modules: Vec<bool>) -> AnyElement {
    const SIDE: f32 = 232.;
    const QUIET: usize = 4;
    div()
        .flex()
        .justify_center()
        .child(
            canvas(
                |_, _, _| (),
                move |bounds, _, window, _| {
                    window.paint_quad(fill(bounds, gpui::white()));
                    let module = bounds.size.width / (width + 2 * QUIET) as f32;
                    for (i, _) in modules.iter().enumerate().filter(|(_, dark)| **dark) {
                        let (x, y) = (i % width + QUIET, i / width + QUIET);
                        let origin = point(
                            bounds.origin.x + module * x as f32,
                            bounds.origin.y + module * y as f32,
                        );
                        window.paint_quad(fill(
                            Bounds::new(origin, size(module, module)),
                            gpui::black(),
                        ));
                    }
                },
            )
            .size(px(SIDE)),
        )
        .into_any_element()
}

/// A dialog card: title, explanation, optional body and a row of buttons.
fn card(
    palette: &Palette,
    title: impl Into<SharedString>,
    text: impl Into<SharedString>,
    body: Option<AnyElement>,
    buttons: Vec<AnyElement>,
) -> AnyElement {
    card_with(palette, title, text, body, buttons, false)
}

/// A [`card`] whose buttons, when `stacked`, go under each other, for three
/// that do not fit beside each other on a phone.
fn card_with(
    palette: &Palette,
    title: impl Into<SharedString>,
    text: impl Into<SharedString>,
    body: Option<AnyElement>,
    buttons: Vec<AnyElement>,
    stacked: bool,
) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .gap_4()
        .w_full()
        .max_w(px(440.))
        .p_5()
        .rounded(px(12.))
        .bg(palette.surface)
        .border_1()
        .border_color(palette.border)
        .shadow_lg()
        .child(
            div()
                .t_title()
                .text_color(palette.foreground)
                .child(title.into()),
        )
        .child(
            div()
                .t_small()
                .text_color(palette.muted_foreground)
                .child(text.into()),
        )
        .children(body)
        .when(!buttons.is_empty(), |d| {
            d.child(if stacked {
                // Under each other, the last and foremost on top.
                div().flex().flex_col_reverse().gap_2().children(buttons)
            } else {
                div()
                    .flex()
                    .flex_wrap()
                    .justify_end()
                    .items_center()
                    .gap_2()
                    .children(buttons)
            })
        })
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::recovery_passphrase_problem as problem;

    #[test]
    fn a_recovery_passphrase_is_optional_but_not_short() {
        assert_eq!(problem("", ""), None);
        assert!(problem("correct", "correct").is_some());
        assert!(problem("correct horse battery", "correct horse").is_some());
        assert_eq!(
            problem("correct horse battery", "correct horse battery"),
            None
        );
    }
}
