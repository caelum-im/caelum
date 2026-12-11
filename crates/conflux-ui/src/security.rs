//! Encryption setup: the sidebar banner that asks to verify this device or
//! set up recovery, and the dialogs for recovery keys and emoji verification.

use conflux_core::{
    AccountId, DeviceTrust, EncryptionStatus, RecoveryStatus, VerificationPeer, VerificationStage,
};
use gpui::{
    AnyElement, AppContext as _, ClipboardItem, Context, Entity, FontWeight,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString, Styled as _,
    Window, div, prelude::FluentBuilder as _, px,
};
use gpui_base::input::{InputEvent, InputState};

use crate::PlatformHooks;
use crate::state::{Account, ChatState, RecoveryTask};
use crate::theme::Palette;
use crate::widgets::{ButtonKind, button, text_field};

pub struct SecurityPanel {
    chat: Entity<ChatState>,
    hooks: PlatformHooks,
    key_input: Entity<InputState>,
    /// The account whose "verify this device" dialog is open.
    open: Option<AccountId>,
    copied: bool,
    _subscriptions: Vec<gpui::Subscription>,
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
        let subscriptions = vec![
            cx.observe(&chat, |_, _, cx| cx.notify()),
            cx.subscribe(&key_input, |this, _, event: &InputEvent, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    this.unlock(cx);
                }
            }),
        ];
        Self {
            chat,
            hooks,
            key_input,
            open: None,
            copied: false,
            _subscriptions: subscriptions,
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
                "Verify this device to read your encrypted message history.".into(),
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
            div()
                .flex()
                .items_center()
                .gap_2()
                .p_2()
                .rounded(px(8.))
                .bg(palette.primary.opacity(0.1))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_xs()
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
                                panel.update(cx, |panel, cx| panel.act(ask, &id, window, cx));
                            },
                        )
                        .flex_none(),
                    )
                })
                .into_any_element(),
        )
    }

    fn act(&mut self, ask: Ask, account: &AccountId, window: &mut Window, cx: &mut Context<Self>) {
        match ask {
            Ask::SetUpRecovery => {
                self.chat
                    .update(cx, |chat, cx| chat.enable_recovery(account, cx));
            }
            Ask::Verify | Ask::FinishRecovery => {
                self.open = Some(account.clone());
                self.key_input.update(cx, |input, cx| {
                    input.set_value("", window, cx);
                    input.focus(window, cx);
                });
                self.chat
                    .update(cx, |chat, cx| chat.clear_recovery(account, cx));
            }
        }
        cx.notify();
    }

    #[cfg(feature = "demo")]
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

    fn close(&mut self, cx: &mut Context<Self>) {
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
                         you compare emojis, in person or on a call."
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
                        .text_2xl()
                        .font_weight(FontWeight::SEMIBOLD)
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
                                .child(div().text_3xl().child(emoji.symbol.clone()))
                                .child(
                                    div()
                                        .text_xs()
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
                    "Compare emojis",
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
                        .into_any_element(),
                        button(
                            "verify-match",
                            "They match",
                            ButtonKind::Primary,
                            palette,
                            confirm(true),
                        )
                        .into_any_element(),
                    ],
                )
            }
            VerificationStage::Confirmed => card(
                palette,
                format!("Waiting for {other}"),
                match person {
                    Some(name) => format!("{name} needs to confirm that the emojis match too."),
                    None => "Confirm that the emojis match on the other device too.".to_owned(),
                },
                None,
                vec![cancel_button("Cancel").into_any_element()],
            ),
            VerificationStage::Done => {
                let panel = cx.entity();
                card(
                    palette,
                    match person {
                        Some(name) => format!("{name} is verified"),
                        None => "Device verified".to_owned(),
                    },
                    match person {
                        Some(name) => format!(
                            "Conflux will warn you if {name}'s identity changes from now on."
                        ),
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
            "You need this key to read your encrypted messages on a new device. Store it \
             somewhere safe, such as a password manager. Conflux will not show it again.",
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
                        done_panel.update(cx, |panel, cx| {
                            panel.copied = false;
                            cx.notify();
                        });
                    },
                )
                .into_any_element(),
            ],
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
        let unlocking = recovery == RecoveryTask::Unlocking;
        let error = match recovery {
            RecoveryTask::Failed(reason) => Some(reason),
            _ => None,
        };
        let can_use_device = encryption.is_some_and(|s| s.device == DeviceTrust::Unverified);
        let chat = self.chat.clone();
        let body = div()
            .flex()
            .flex_col()
            .gap_3()
            .child(text_field(
                "recovery-key-field",
                "Recovery key or passphrase",
                &self.key_input,
                palette,
                window,
                cx,
            ))
            .children(error.map(|e| div().text_sm().text_color(palette.destructive).child(e)))
            .child(
                button(
                    "unlock",
                    if unlocking { "Unlocking…" } else { "Unlock" },
                    ButtonKind::Primary,
                    palette,
                    cx.listener(|this, _, _, cx| this.unlock(cx)),
                )
                .disabled(unlocking),
            )
            .when(can_use_device, |d| {
                d.child(
                    div()
                        .text_xs()
                        .text_color(palette.muted_foreground)
                        .flex()
                        .justify_center()
                        .child("or"),
                )
                .child(button(
                    "verify-with-device",
                    "Verify with another device",
                    ButtonKind::Secondary,
                    palette,
                    move |_, _, cx| {
                        chat.update(cx, |chat, cx| chat.start_verification(&id, cx));
                    },
                ))
            })
            .into_any_element();
        card(
            palette,
            "Verify this device",
            "Encrypted messages can only be read on devices you trust. Enter the recovery key \
             you saved when you set up encryption, or confirm emojis on a device that is \
             already signed in.",
            Some(body),
            vec![
                button(
                    "unlock-cancel",
                    "Cancel",
                    ButtonKind::Ghost,
                    palette,
                    cx.listener(|this, _, _, cx| this.close(cx)),
                )
                .into_any_element(),
            ],
        )
    }
}

impl Render for SecurityPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::get(cx);
        let chat = self.chat.read(cx);
        // A running verification wins, then a key to save, then the dialog
        // the user opened.
        let verification = chat.accounts.iter().find_map(|a| {
            a.verification
                .clone()
                .map(|stage| (a.id.clone(), stage, a.verification_with.clone()))
        });
        let new_key = chat.accounts.iter().find_map(|a| match &a.recovery {
            RecoveryTask::NewKey(key) => Some((a.id.clone(), key.clone())),
            _ => None,
        });
        let opened = self
            .open
            .as_ref()
            .and_then(|id| chat.account(id))
            .map(|a| (a.id.clone(), a.recovery.clone(), a.encryption));
        let dialog = if let Some((account, stage, peer)) = verification {
            Some(self.render_verification(&account, &stage, &peer, &palette, cx))
        } else if let Some((account, key)) = new_key {
            Some(self.render_new_key(&account, &key, &palette, cx))
        } else if let Some((account, recovery, encryption)) = opened {
            Some(self.render_unlock(account, recovery, encryption, &palette, window, cx))
        } else {
            None
        };
        let Some(dialog) = dialog else {
            return div().into_any_element();
        };
        div()
            .id("security-overlay")
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .p_4()
            .pb(px(16. + self.hooks.keyboard_height()))
            .bg(gpui::black().opacity(0.5))
            .occlude()
            .child(dialog)
            .into_any_element()
    }
}

/// A dialog card: title, explanation, optional body and a row of buttons.
fn card(
    palette: &Palette,
    title: impl Into<SharedString>,
    text: impl Into<SharedString>,
    body: Option<AnyElement>,
    buttons: Vec<AnyElement>,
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
                .text_lg()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette.foreground)
                .child(title.into()),
        )
        .child(
            div()
                .text_sm()
                .text_color(palette.muted_foreground)
                .child(text.into()),
        )
        .children(body)
        .child(div().flex().justify_end().gap_2().children(buttons))
        .into_any_element()
}
