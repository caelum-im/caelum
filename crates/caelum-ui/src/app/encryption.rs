// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! A conversation's encryption: its panel, the other person's identity, and
//! changes of it.

use caelum_core::{
    Conversation, ConversationSecurity, IdentityChange, IdentityTrust, KeyTrust, PeerIdentity,
    group_fingerprint,
};
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, Context, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, div,
};

use super::{CaelumApp, action_chip};
use crate::icons::{Icon, icon};
use crate::layout::{Edge as _, chip_row};
use crate::motion::HoverFadeExt as _;
use crate::theme::{Palette, Type as _};
use crate::widgets::{
    Button, ButtonKind, Tone, badge, button, icon_button_in, notice, selectable, target_size,
};
use crate::zoom::px;

impl CaelumApp {
    /// People in the open chat whose identity changed: acknowledge it for
    /// someone who was not verified, or verify again or withdraw the
    /// verification for someone who was. A direct chat's peer whose
    /// verification broke has the contact banner instead.
    pub(super) fn render_identity_changes(
        &self,
        conversation: &Conversation,
        own_verified: bool,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let peer = conversation
            .peer
            .as_ref()
            .filter(|p| p.trust == IdentityTrust::Changed)
            .map(|p| p.user_id.clone());
        let changes: Vec<IdentityChange> = self
            .chat
            .read(cx)
            .open_identity_changes()
            .iter()
            .filter(|c| !(c.verified_before && peer.as_deref() == Some(c.user_id.as_str())))
            .cloned()
            .collect();
        if changes.is_empty() {
            return None;
        }
        let mut banner = div().flex().flex_col().flex_none();
        for (i, change) in changes.into_iter().enumerate() {
            let text = if change.verified_before {
                format!(
                    "{}'s identity changed since you verified them.",
                    change.name
                )
            } else {
                format!(
                    "{}'s identity was reset. This happens when they set up encryption \
                     again, or when someone tries to read their messages.",
                    change.name
                )
            };
            let mut actions = Vec::new();
            let user = change.user_id.clone();
            if change.verified_before {
                actions.push(button(
                    ("identity-change-withdraw", i),
                    "Withdraw verification",
                    ButtonKind::Outline,
                    palette,
                    cx.listener(move |this, _, _, cx| {
                        let user = user.clone();
                        this.chat
                            .update(cx, |chat, _| chat.withdraw_verification(user))
                    }),
                ));
                if own_verified {
                    let (user, name) = (change.user_id.clone(), change.name.clone());
                    actions.push(button(
                        ("identity-change-verify", i),
                        "Verify again",
                        ButtonKind::Primary,
                        palette,
                        cx.listener(move |this, _, _, cx| {
                            let (user, name) = (user.clone(), name.clone());
                            this.chat
                                .update(cx, |chat, cx| chat.verify_user(user, name, cx))
                        }),
                    ));
                }
            } else {
                actions.push(button(
                    ("identity-change-ok", i),
                    "OK",
                    ButtonKind::Outline,
                    palette,
                    cx.listener(move |this, _, _, cx| {
                        let user = user.clone();
                        this.chat.update(cx, |chat, _| chat.accept_identity(user))
                    }),
                ));
            }
            banner = banner.child(notice(
                if change.verified_before {
                    Tone::Warning
                } else {
                    Tone::Info
                },
                Icon::ShieldAlert,
                text,
                actions.into_iter().map(|b| b.into_any_element()).collect(),
                palette,
            ));
        }
        Some(banner.into_any_element())
    }

    /// What can be done about a direct chat peer's identity: verify them,
    /// once this device is verified, or withdraw a verification their
    /// changed identity broke.
    pub(super) fn identity_actions(
        &self,
        peer: &PeerIdentity,
        name: &str,
        can_verify: bool,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> Vec<crate::motion::HoverFade<gpui_base::Button>> {
        let mut actions = Vec::new();
        if peer.trust == IdentityTrust::Changed {
            let user = peer.user_id.clone();
            actions.push(button(
                "identity-withdraw",
                "Withdraw verification",
                ButtonKind::Outline,
                palette,
                cx.listener(move |this, _, _, cx| {
                    let user = user.clone();
                    this.chat
                        .update(cx, |chat, _| chat.withdraw_verification(user))
                }),
            ));
        }
        if can_verify && peer.trust != IdentityTrust::Verified {
            let (user, name) = (peer.user_id.clone(), name.to_owned());
            actions.push(button(
                "identity-verify",
                if peer.trust == IdentityTrust::Changed {
                    "Verify again".to_owned()
                } else {
                    format!("Verify {name}")
                },
                ButtonKind::Primary,
                palette,
                cx.listener(move |this, _, _, cx| {
                    let (user, name) = (user.clone(), name.clone());
                    this.chat
                        .update(cx, |chat, cx| chat.verify_user(user, name, cx))
                }),
            ));
        }
        actions
    }

    /// The identity panel under a Matrix direct chat's header.
    pub(super) fn render_identity(
        &self,
        peer: &PeerIdentity,
        name: &str,
        own_verified: bool,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let status = match peer.trust {
            IdentityTrust::Verified => format!(
                "You verified {name} ({}). {} will warn you if their identity changes.",
                peer.user_id,
                crate::app_name()
            ),
            IdentityTrust::Unverified => format!(
                "{name} ({}) is not verified. Compare emojis with them, in person or on a \
                 call, to make sure your messages reach them and no one else.",
                peer.user_id
            ),
            IdentityTrust::Changed => format!(
                "{name}'s identity ({}) changed since you verified them. This happens when \
                 they reset their encryption, or when someone tries to read their messages.",
                peer.user_id
            ),
        };
        let (mark, color) = match peer.trust {
            IdentityTrust::Verified => (Icon::ShieldCheck, palette.brand),
            IdentityTrust::Unverified => (Icon::Shield, palette.muted_foreground),
            IdentityTrust::Changed => (Icon::ShieldAlert, palette.destructive),
        };
        // A changed identity's banner has the actions already.
        let actions = if peer.trust == IdentityTrust::Changed {
            Vec::new()
        } else {
            self.identity_actions(peer, name, own_verified, palette, cx)
        };
        div()
            .id("identity-panel")
            .flex()
            .flex_col()
            .flex_none()
            .gap_3()
            .px_4()
            .py_2()
            .border_b_1()
            .border_color(palette.border)
            .bg(palette.surface)
            .child(
                div()
                    .flex()
                    .items_start()
                    .gap_3()
                    // The close button under the header's last one.
                    .icon_at_end()
                    .child(icon(mark, 18., color).flex_none())
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .t_small()
                            .text_color(palette.foreground)
                            .child(status),
                    )
                    .child(
                        icon_button_in(
                            "identity-close",
                            Icon::X,
                            16.,
                            palette.muted_foreground,
                            "Close",
                            palette,
                            cx.listener(|this, _, _, cx| {
                                this.open.panel = None;
                                cx.notify();
                            }),
                        )
                        // Centred on the first line without making it taller.
                        .my((px(18.) - target_size(32.)) / 2.),
                    ),
            )
            .when(
                !own_verified && peer.trust != IdentityTrust::Verified,
                |d| {
                    d.child(
                        div()
                            // Past the icon and its gap.
                            .pl(px(30.))
                            .t_meta()
                            .text_color(palette.muted_foreground)
                            .child("Verify this device first; then you can verify others."),
                    )
                },
            )
            .when(!actions.is_empty(), |d| {
                d.child(div().flex().justify_end().gap_2().children(actions))
            })
    }

    /// The encryption panel under a chat's header: the switch, this
    /// device's fingerprint, and the devices messages are encrypted for.
    /// `group` for a room, whose members' devices are listed; `own` is the
    /// user's address.
    pub(super) fn render_encryption(
        &self,
        security: ConversationSecurity,
        name: &str,
        group: bool,
        own: &str,
        palette: &Palette,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let enabled = security.enabled;
        let status = match (enabled, security.available, group) {
            (true, true, false) => {
                format!("Messages to {name} are end-to-end encrypted with OMEMO.")
            }
            (true, true, true) => {
                format!("Messages in {name} are end-to-end encrypted with OMEMO for its members.")
            }
            (true, false, false) => format!(
                "Encryption is on, but {name} has no OMEMO devices now, so messages cannot \
                 be sent. Turn it off to send them unencrypted."
            ),
            (true, false, true) => format!(
                "Encryption is on, but no member of {name} has OMEMO devices now, so messages \
                 cannot be sent. Turn it off to send them unencrypted."
            ),
            (false, true, false) => format!("Messages to {name} are not end-to-end encrypted."),
            (false, true, true) => format!("Messages in {name} are not end-to-end encrypted."),
            (false, false, false) => {
                format!("{name} has not published OMEMO keys, so messages cannot be encrypted yet.")
            }
            (false, false, true) => format!(
                "No member of {name} has published OMEMO keys, so messages cannot be encrypted \
                 yet."
            ),
        };
        let muted = palette.muted_foreground;
        let mono = gpui_base::Theme::global(cx).tokens.typography.mono.clone();
        let total = security.devices.len();
        let verified = security
            .devices
            .iter()
            .filter(|d| d.trust == KeyTrust::Verified)
            .count();
        let undecided = security
            .devices
            .iter()
            .filter(|d| d.active && d.trust == KeyTrust::Undecided)
            .count();
        let summary = match total {
            0 => "No devices known yet".to_owned(),
            1 => format!("1 device · {verified} verified"),
            n => format!("{n} devices · {verified} verified"),
        };
        let mut devices = div().flex().flex_col().gap_3();
        for device in security.devices.iter().filter(|_| self.open.show_devices) {
            let owner = if device.owner == own {
                "Your other device".to_owned()
            } else if group {
                format!("{}'s device", device.owner)
            } else {
                format!("{name}'s device")
            };
            let mut label = owner;
            if !device.active {
                label.push_str(" · no longer in use");
            }
            let key = format!("{}/{}", device.owner, device.device);
            // Their words end where the close button above does.
            let mut chips = chip_row().flex_none().flex_nowrap().chip_words_at_end();
            if device.fingerprint.is_some() {
                for (trust, text) in [
                    (KeyTrust::Verified, "Verify"),
                    (KeyTrust::Untrusted, "Distrust"),
                ] {
                    if device.trust == trust {
                        continue;
                    }
                    let (owner, id) = (device.owner.clone(), device.device.clone());
                    let danger = trust == KeyTrust::Untrusted;
                    chips = chips.child(
                        action_chip(format!("trust-{text}-{key}"), text, None, palette)
                            .when(danger, |d| d.text_color(palette.destructive))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let (owner, id) = (owner.clone(), id.clone());
                                this.chat
                                    .update(cx, |chat, _| chat.set_key_trust(owner, id, trust));
                            })),
                    );
                }
            }
            let (mark, mark_color) = match device.trust {
                KeyTrust::Verified => (Icon::ShieldCheck, palette.brand),
                KeyTrust::Untrusted => (Icon::ShieldX, palette.destructive),
                _ => (Icon::Shield, muted),
            };
            devices = devices.child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .when(!device.active, |d| d.opacity(0.6))
                    .child(icon(mark, 18., mark_color))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .t_meta()
                                    .text_color(muted)
                                    .child(format!("{label} · {}", trust_label(device.trust))),
                            )
                            .child(
                                selectable(
                                    gpui::ElementId::Name(format!("fingerprint-{key}").into()),
                                    match &device.fingerprint {
                                        Some(f) => group_fingerprint(f),
                                        None => "Key not fetched yet".to_owned(),
                                    },
                                )
                                .when(device.fingerprint.is_some(), |d| {
                                    d.font_family(mono.clone())
                                })
                                .t_meta()
                                .text_color(palette.foreground),
                            ),
                    )
                    .child(chips),
            );
        }

        // Working encryption needs no more than a line; turning it off is
        // rare and waits in the expanded part. When it is off or cannot work,
        // the whole story and the way to turn it on lead.
        let healthy = enabled && security.available;
        let headline = if healthy {
            "End-to-end encrypted with OMEMO".to_owned()
        } else {
            status
        };
        let turn_on = (!enabled && !self.open.confirm_encryption_off).then(|| {
            button(
                "encryption-toggle",
                "Turn on",
                ButtonKind::Primary,
                palette,
                cx.listener(|this, _, _, cx| {
                    this.chat.update(cx, |chat, _| chat.set_encryption(true));
                }),
            )
        });
        let turn_off = (enabled && !self.open.confirm_encryption_off).then(|| {
            button(
                "encryption-toggle",
                "Turn off encryption…",
                ButtonKind::Ghost,
                palette,
                cx.listener(|this, _, _, cx| {
                    this.open.confirm_encryption_off = true;
                    this.open.show_devices = true;
                    cx.notify();
                }),
            )
            .text_color(palette.destructive)
            .h(target_size(32.))
        });
        let show_devices = self.open.show_devices;
        let hover = palette.accent;
        // Past the icons (18px and a 12px gap) that lead the other lines.
        let text_inset = 30.;
        let own_fingerprint = div()
            .flex()
            .flex_col()
            .pl(px(text_inset))
            .gap(px(2.))
            .child(
                div()
                    .t_meta()
                    .text_color(muted)
                    .child(format!("This device · {}", security.own_device)),
            )
            .child(
                selectable(
                    "own-fingerprint",
                    group_fingerprint(&security.own_fingerprint),
                )
                .font_family(mono)
                .t_meta()
                .text_color(palette.foreground),
            );

        div()
            .id("encryption-panel")
            .flex()
            .flex_col()
            .flex_none()
            .gap_3()
            .px_4()
            .py_2()
            .max_h(px(380.))
            .overflow_y_scroll()
            .border_b_1()
            .border_color(palette.border)
            .bg(palette.surface)
            .child(
                div()
                    .flex()
                    .items_center()
                    // With the button's own padding, the text starts where
                    // the devices' does below.
                    .gap_1()
                    // The close button under the header's last one.
                    .icon_at_end()
                    .child(icon(
                        if enabled { Icon::Lock } else { Icon::LockOpen },
                        18.,
                        if healthy {
                            palette.brand
                        } else {
                            palette.warning
                        },
                    ))
                    .child(
                        Button::new("devices-toggle")
                            .hover_fade(gpui::transparent_black(), hover)
                            .accessibility_label(if show_devices {
                                "Hide keys and devices"
                            } else {
                                "Show keys and devices"
                            })
                            .flex()
                            .items_center()
                            .justify_start()
                            .gap_2()
                            .flex_1()
                            .min_w_0()
                            .min_h(target_size(40.))
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.open.show_devices = !this.open.show_devices;
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .t_small()
                                            .text_color(palette.foreground)
                                            .child(headline),
                                    )
                                    .child(div().t_meta().text_color(muted).child(summary)),
                            )
                            .when(undecided > 0, |d| {
                                d.child(badge(
                                    format!("{undecided} new"),
                                    palette.warning,
                                    palette.background,
                                ))
                            })
                            .child(icon(
                                if show_devices {
                                    Icon::ChevronUp
                                } else {
                                    Icon::ChevronDown
                                },
                                16.,
                                muted,
                            )),
                    )
                    .children(turn_on.map(|b| b.mr_1()))
                    .child(icon_button_in(
                        "encryption-close",
                        Icon::X,
                        16.,
                        muted,
                        "Close",
                        palette,
                        cx.listener(|this, _, _, cx| {
                            this.open.panel = None;
                            this.open.confirm_encryption_off = false;
                            cx.notify();
                        }),
                    )),
            )
            .when(show_devices, |d| {
                d.child(own_fingerprint)
                    .when(total > 0, |d| d.child(devices))
                    .child(div().pl(px(text_inset)).t_meta().text_color(muted).child(format!(
                        "Compare these fingerprints with the ones {name}'s devices show, then \
                     verify them. Once a device is verified, new ones aren't encrypted for \
                     until you verify them too."
                    )))
                    // Its label, not its edge, on the texts' line.
                    .children(turn_off.map(|b| div().flex().pl(px(text_inset - 12.)).child(b)))
            })
            .when(self.open.confirm_encryption_off, |d| {
                d.child(self.render_encryption_confirm(palette, cx))
            })
    }

    /// The question before encryption is turned off.
    pub(super) fn render_encryption_confirm(
        &self,
        palette: &Palette,
        cx: &Context<Self>,
    ) -> AnyElement {
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_x_2()
            .gap_y_3()
            .p_3()
            .rounded(px(10.))
            .bg(palette.warning.opacity(0.12))
            .child(
                div()
                    .flex_1()
                    .min_w(px(200.))
                    .t_small()
                    .text_color(palette.foreground)
                    .child(
                        "Turn off encryption? What you send from now on can be read on the \
                         servers it passes through.",
                    ),
            )
            // Together, so neither wraps without the other.
            .child(
                div()
                    .flex()
                    .flex_none()
                    .gap_2()
                    .ml_auto()
                    .child(button(
                        "encryption-off-cancel",
                        "Keep it on",
                        ButtonKind::Outline,
                        palette,
                        cx.listener(|this, _, _, cx| {
                            this.open.confirm_encryption_off = false;
                            cx.notify();
                        }),
                    ))
                    .child(button(
                        "encryption-off",
                        "Turn off",
                        ButtonKind::Danger,
                        palette,
                        cx.listener(|this, _, _, cx| {
                            this.open.confirm_encryption_off = false;
                            this.chat.update(cx, |chat, _| chat.set_encryption(false));
                        }),
                    )),
            )
            .into_any_element()
    }
}

/// What a device's trust means, in a few words.
pub(super) fn trust_label(trust: KeyTrust) -> &'static str {
    match trust {
        KeyTrust::Undecided => "Not trusted yet",
        KeyTrust::Blind => "Trusted, not verified",
        KeyTrust::Verified => "Verified",
        KeyTrust::Untrusted => "Distrusted",
    }
}
