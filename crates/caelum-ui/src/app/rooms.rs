// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Managing a Matrix room from its details: how the user files it
//! (favourite, low priority, their own groups, marked unread), its pinned
//! messages, what moderators do to members, its addresses, who may join
//! and read it, encryption and upgrades. Also the banners a replaced room
//! and pinned messages put over the timeline, and the report dialog.

use crate::layout::{Edge as _, chip_row, reach, word_chip_row};
use crate::zoom::px;
use caelum_core::{
    Conversation, ConversationId, ConversationTag, Member, Membership, Message, OWNER_POWER,
    ReportTarget, RoomSettings,
};
use gpui::{
    AnyElement, AppContext as _, Context, Entity, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window,
    div, prelude::FluentBuilder as _,
};
use gpui_base::input::{InputEvent, InputState};

use super::spaces::SpaceChange;
use super::{CaelumApp, action_chip};
use crate::icons::{Icon, icon};
use crate::motion::HoverFadeExt as _;
use crate::theme::{Palette, Type as _};
use crate::widgets::{ButtonKind, Tone, button, notice, text_field};

/// How long the user may pause typing an address before the user
/// directory is asked.
const LOOKUP_DELAY: std::time::Duration = std::time::Duration::from_millis(350);
/// Pinned messages listed before "Show all".
const PINNED_SHOWN: usize = 3;

/// An action that waits for the user to confirm it.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Confirm {
    Kick {
        user: String,
        name: String,
    },
    Ban {
        user: String,
        name: String,
    },
    /// A power level of the user's choosing for a member.
    SetLevel {
        user: String,
    },
    Encrypt,
    Upgrade,
    /// Closing the room for everyone.
    Destroy,
}

/// What the details panel and dialogs for rooms keep between renders.
pub(super) struct RoomUi {
    /// Why a member is removed or banned.
    pub reason: Entity<InputState>,
    /// The power level to give a member.
    pub level: Entity<InputState>,
    pub alias: Entity<InputState>,
    pub tag: Entity<InputState>,
    /// What the report dialog is about, and how it names it, while shown.
    pub report: Option<(ReportTarget, String)>,
    pub report_reason: Entity<InputState>,
    /// What the user set in the room settings dialog.
    pub form: Option<super::room_form::RoomFormUi>,
    /// A new name for the space being browsed, and whom to invite to it.
    pub space_name: Entity<InputState>,
    pub space_topic: Entity<InputState>,
    pub space_invite: Entity<InputState>,
    pub directory_query: Entity<InputState>,
    pub directory_server: Entity<InputState>,
    /// A user directory lookup waiting for the user to stop typing.
    lookup: Option<Task<()>>,
}

impl RoomUi {
    pub(super) fn new(
        hooks: &crate::PlatformHooks,
        window: &mut Window,
        cx: &mut Context<CaelumApp>,
    ) -> Self {
        let new = |placeholder: &'static str, window: &mut Window, cx: &mut Context<CaelumApp>| {
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder))
        };
        let reason = new("Reason (optional)", window, cx);
        let level = new("", window, cx);
        let alias = new("#name:server, or just a name", window, cx);
        let tag = new("Work, Family…", window, cx);
        let report_reason = new("What is wrong", window, cx);
        let space_name = new("Name", window, cx);
        let space_topic = new("What it is about", window, cx);
        let space_invite = new("@friend:example.org", window, cx);
        let directory_query = new("Search rooms", window, cx);
        let directory_server = new("Your server", window, cx);
        for input in [
            &reason,
            &tag,
            &report_reason,
            &space_name,
            &space_topic,
            &directory_query,
        ] {
            hooks.bind_input(input, crate::ime::Field::Prose, window, cx);
        }
        for input in [&level, &alias, &space_invite, &directory_server] {
            hooks.bind_input(input, crate::ime::Field::Address, window, cx);
        }
        Self {
            reason,
            level,
            alias,
            tag,
            report: None,
            report_reason,
            form: None,
            space_name,
            space_topic,
            space_invite,
            directory_query,
            directory_server,
            lookup: None,
        }
    }

    /// What the fields do on Enter, and the address fields that look
    /// people up as the user types.
    pub(super) fn subscriptions(
        &self,
        lookups: [&Entity<InputState>; 3],
        window: &mut Window,
        cx: &mut Context<CaelumApp>,
    ) -> Vec<Subscription> {
        let mut subscriptions = vec![
            cx.subscribe_in(&self.level, window, |this, _, event: &InputEvent, _, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    this.set_member_level(cx);
                }
            }),
            cx.subscribe_in(
                &self.alias,
                window,
                |this, _, event: &InputEvent, window, cx| {
                    if let InputEvent::PressEnter { .. } = event {
                        this.add_alias(window, cx);
                    }
                },
            ),
            cx.subscribe_in(
                &self.tag,
                window,
                |this, _, event: &InputEvent, window, cx| {
                    if let InputEvent::PressEnter { .. } = event {
                        this.add_tag(window, cx);
                    }
                },
            ),
            cx.subscribe_in(
                &self.report_reason,
                window,
                |this, _, event: &InputEvent, window, cx| {
                    if let InputEvent::PressEnter { .. } = event {
                        this.send_report(window, cx);
                    }
                },
            ),
        ];
        for (input, change) in [
            (&self.space_name, SpaceChange::Name),
            (&self.space_topic, SpaceChange::Topic),
            (&self.space_invite, SpaceChange::Invite),
        ] {
            subscriptions.push(cx.subscribe(input, move |this, _, event: &InputEvent, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    this.submit_space_change(change, cx);
                }
            }));
        }
        for input in [&self.directory_query, &self.directory_server] {
            subscriptions.push(cx.subscribe(input, |this, _, event: &InputEvent, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    this.search_directory(cx);
                }
            }));
        }
        for input in lookups {
            subscriptions.push(cx.subscribe(input, |this, input, event: &InputEvent, cx| {
                if let InputEvent::Change = event {
                    this.lookup_users(input, cx);
                }
            }));
        }
        subscriptions
    }
}

impl CaelumApp {
    /// Looks up what an address field holds in the user directory, once the
    /// user pauses typing.
    fn lookup_users(&mut self, input: Entity<InputState>, cx: &mut Context<Self>) {
        let query = input.read(cx).value().trim().to_owned();
        // A whole address needs no lookup; the last of several does.
        let query = query
            .rsplit(|c: char| c == ',' || c.is_whitespace())
            .next()
            .unwrap_or_default()
            .to_owned();
        self.rooms.lookup = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(LOOKUP_DELAY).await;
            let _ = this.update(cx, |this, cx| {
                this.chat.update(cx, |chat, _| chat.search_users(query));
                cx.notify();
            });
        }));
    }

    /// People the user directory found for what `input` holds, to pick one
    /// with `pick`.
    pub(super) fn render_user_matches(
        &self,
        input: &Entity<InputState>,
        id: &'static str,
        palette: &Palette,
        cx: &Context<Self>,
        pick: impl Fn(&mut Self, Member, &mut Window, &mut Context<Self>) + Clone + 'static,
    ) -> Option<AnyElement> {
        let typed = input.read(cx).value().trim().to_owned();
        let last = typed
            .rsplit(|c: char| c == ',' || c.is_whitespace())
            .next()
            .unwrap_or_default()
            .to_owned();
        let chat = self.chat.read(cx);
        let account = chat.active()?;
        let found = chat.user_matches(&last);
        if found.is_empty() || found.iter().any(|m| m.id == last) {
            return None;
        }
        let rows = found.iter().take(6).enumerate().map(|(ix, member)| {
            let picked = member.clone();
            let pick = pick.clone();
            div()
                .id((id, ix))
                .flex()
                .items_center()
                .gap_2()
                .px_2()
                .py_1()
                .rounded(px(6.))
                .cursor_pointer()
                .hover_fade(gpui::transparent_black(), palette.accent)
                .child(crate::widgets::avatar_or_image(
                    account.shown_avatar(member.avatar.as_deref()),
                    &member.id,
                    &member.name,
                    28.,
                    palette,
                ))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .min_w_0()
                        .child(
                            div()
                                .truncate()
                                .t_small()
                                .text_color(palette.foreground)
                                .child(member.name.clone()),
                        )
                        .child(
                            div()
                                .truncate()
                                .t_meta()
                                .text_color(palette.muted_foreground)
                                .child(member.id.clone()),
                        ),
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    pick(this, picked.clone(), window, cx);
                    cx.notify();
                }))
        });
        Some(
            div()
                .flex()
                .flex_col()
                .p_1()
                .rounded(px(8.))
                .border_1()
                .border_color(palette.border)
                .bg(palette.background)
                .child(
                    div()
                        .px_2()
                        .py_1()
                        .t_meta()
                        .text_color(palette.muted_foreground)
                        .child("People found"),
                )
                .children(rows)
                .into_any_element(),
        )
    }

    /// Puts the open room in the group the tag field names.
    fn add_tag(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.rooms.tag.read(cx).value().trim().to_owned();
        if name.is_empty() {
            return;
        }
        self.chat.update(cx, |chat, _| {
            chat.send_open(|conversation| caelum_core::ConversationCommand::SetTag {
                conversation,
                tag: ConversationTag::User(name),
                on: true,
            })
        });
        self.rooms
            .tag
            .update(cx, |input, cx| input.set_value("", window, cx));
        cx.notify();
    }

    /// Opens the dialog to report `target`, which `what` names.
    pub(super) fn start_report(
        &mut self,
        target: ReportTarget,
        what: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.rooms.report = Some((target, what));
        self.rooms.report_reason.update(cx, |input, cx| {
            input.set_value("", window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    fn send_report(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((target, _)) = self.rooms.report.take() else {
            return;
        };
        let reason = self.rooms.report_reason.read(cx).value().trim().to_owned();
        self.chat.update(cx, |chat, _| {
            chat.send_active(caelum_core::AccountCommand::Report { target, reason })
        });
        self.rooms
            .report_reason
            .update(cx, |input, cx| input.set_value("", window, cx));
        cx.notify();
    }

    /// Lists the public rooms the directory fields ask for.
    pub(super) fn search_directory(&mut self, cx: &mut Context<Self>) {
        let query = self.rooms.directory_query.read(cx).value().to_string();
        let server = self.rooms.directory_server.read(cx).value().to_string();
        self.chat.update(cx, |chat, cx| {
            chat.browse_directory(Some(server), query, cx)
        });
    }

    /// Sends a command about the open conversation.
    pub(super) fn command<C: Into<caelum_core::BackendCommand>>(
        &self,
        cx: &mut Context<Self>,
        command: impl FnOnce(caelum_core::ConversationId) -> C,
    ) {
        self.chat.update(cx, |chat, _| chat.send_open(command));
    }

    /// The section that files the conversation: with `marks`, favourite,
    /// low priority and marked unread, and the user's own groups.
    pub(super) fn render_organize(
        &self,
        marks: bool,
        conversation: &Conversation,
        palette: &Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> gpui::Div {
        let toggle = |id: &'static str, glyph: Icon, label: &'static str, on: bool| {
            action_chip(
                id.into(),
                label,
                Some(icon(
                    glyph,
                    14.,
                    if on {
                        palette.brand
                    } else {
                        palette.foreground
                    },
                )),
                palette,
            )
            .selected(on)
            // Outlined, on or off, so their edges line up with the fields.
            .border_1()
            .border_color(if on { palette.brand } else { palette.border })
        };
        let favourite = conversation.favourite;
        let low = conversation.low_priority;
        let marked = conversation.marked_unread;
        let chips = div()
            .flex()
            .flex_wrap()
            .gap_2()
            .child(
                toggle("info-favourite", Icon::Star, "Favourite", favourite).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.command(cx, |conversation| {
                            caelum_core::ConversationCommand::SetTag {
                                conversation,
                                tag: ConversationTag::Favourite,
                                on: !favourite,
                            }
                        })
                    },
                )),
            )
            .child(
                toggle("info-low", Icon::ChevronsDown, "Low priority", low).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.command(cx, |conversation| {
                            caelum_core::ConversationCommand::SetTag {
                                conversation,
                                tag: ConversationTag::LowPriority,
                                on: !low,
                            }
                        })
                    },
                )),
            )
            .child(
                toggle("info-unread", Icon::CircleDot, "Marked unread", marked).on_click(
                    cx.listener(move |this, _, _, cx| {
                        this.command(cx, |conversation| {
                            caelum_core::ConversationCommand::SetMarkedUnread {
                                conversation,
                                unread: !marked,
                            }
                        })
                    }),
                ),
            );
        // The room's groups, and the user's other groups to add it to.
        let own = &conversation.tags;
        let others: Vec<String> = self
            .chat
            .read(cx)
            .tags()
            .into_iter()
            .filter(|t| !own.contains(t))
            .collect();
        let grouped = !own.is_empty() || !others.is_empty();
        let groups = chip_row()
            .children(own.iter().map(|tag| {
                let name = tag.clone();
                action_chip(
                    format!("info-tag-{tag}"),
                    tag.clone(),
                    Some(icon(Icon::X, 12., palette.muted_foreground)),
                    palette,
                )
                .border_1()
                .border_color(palette.border)
                .accessibility_label(format!("Take it out of {tag}"))
                .on_click(cx.listener(move |this, _, _, cx| {
                    let tag = ConversationTag::User(name.clone());
                    this.command(cx, |conversation| {
                        caelum_core::ConversationCommand::SetTag {
                            conversation,
                            tag,
                            on: false,
                        }
                    })
                }))
            }))
            .children(others.into_iter().map(|tag| {
                let name = tag.clone();
                action_chip(
                    format!("info-add-tag-{tag}"),
                    tag.clone(),
                    Some(icon(Icon::Plus, 12., palette.muted_foreground)),
                    palette,
                )
                .text_color(palette.muted_foreground)
                .border_1()
                .border_color(palette.border)
                .accessibility_label(format!("Put it in {tag}"))
                .on_click(cx.listener(move |this, _, _, cx| {
                    let tag = ConversationTag::User(name.clone());
                    this.command(cx, |conversation| {
                        caelum_core::ConversationCommand::SetTag {
                            conversation,
                            tag,
                            on: true,
                        }
                    })
                }))
            }));
        div()
            .flex()
            .flex_col()
            .gap_3()
            .when(marks, |d| d.child(chips))
            .when(grouped, |d| d.child(groups))
            .child(field_row(
                "info-tag",
                "New group",
                &self.rooms.tag,
                "Add",
                palette,
                window,
                cx,
                |this, window, cx| this.add_tag(window, cx),
            ))
    }

    /// The room's pinned messages, to show one or unpin it.
    pub(super) fn render_pinned(
        &self,
        settings: &RoomSettings,
        palette: &Palette,
        cx: &Context<Self>,
    ) -> Option<gpui::Div> {
        if settings.pinned.is_empty() {
            return None;
        }
        let pinned = self.chat.read(cx).open_pinned();
        // In the order pinned, latest first.
        let mut messages: Vec<&Message> = settings
            .pinned
            .iter()
            .rev()
            .filter_map(|id| pinned.iter().find(|m| m.event_id.as_deref() == Some(id)))
            .collect();
        let missing = settings.pinned.len() - messages.len();
        let total = messages.len();
        if !self.open.all_pinned {
            messages.truncate(PINNED_SHOWN);
        }
        let can_pin = settings.can_pin;
        let mut list = div().flex().flex_col().gap_1();
        for (ix, message) in messages.into_iter().enumerate() {
            let shown = message.clone();
            let event_id = message.event_id.clone().unwrap_or_default();
            list = list.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .id(("pinned", ix))
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .chip_words_at_start()
                            .px_2()
                            .py_1()
                            .rounded(px(8.))
                            .cursor_pointer()
                            .hover_fade(gpui::transparent_black(), palette.accent)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.show_pinned(&shown, window, cx)
                            }))
                            .child(
                                div()
                                    .truncate()
                                    .t_meta()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.foreground)
                                    .child(message.sender_name.clone()),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .t_small()
                                    .text_color(palette.muted_foreground)
                                    .child(message.preview()),
                            ),
                    )
                    .when(can_pin, |d| {
                        d.child(
                            crate::widgets::icon_button_in(
                                gpui::ElementId::Name(format!("unpin-{event_id}").into()),
                                Icon::PinOff,
                                15.,
                                palette.muted_foreground,
                                "Unpin",
                                palette,
                                cx.listener(move |this, _, _, cx| {
                                    let event_id = event_id.clone();
                                    this.command(cx, |conversation| {
                                        caelum_core::RoomCommand::SetPinned {
                                            conversation,
                                            event_id,
                                            pinned: false,
                                        }
                                    })
                                }),
                            )
                            .icon_at_end(),
                        )
                    }),
            );
        }
        if missing > 0 {
            list = list.child(div().t_meta().text_color(palette.muted_foreground).child(
                match missing {
                    1 => "1 more is loading or cannot be shown.".to_owned(),
                    n => format!("{n} more are loading or cannot be shown."),
                },
            ));
        }
        if total > PINNED_SHOWN && !self.open.all_pinned {
            list = list.child(
                word_chip_row().pt_1().child(
                    action_chip(
                        "info-all-pinned".into(),
                        "Show all",
                        Some(icon(Icon::ChevronDown, 14., palette.foreground)),
                        palette,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.open.all_pinned = true;
                        cx.notify();
                    })),
                ),
            );
        }
        Some(list)
    }

    /// Back to the timeline at a pinned message, if it is loaded.
    fn show_pinned(&mut self, message: &Message, window: &mut Window, cx: &mut Context<Self>) {
        if self.open.show_details && window.viewport_size().width < px(super::WIDE_LAYOUT) {
            self.open.show_details = false;
        }
        self.go_to(message, cx);
    }

    /// Lets the user pick a picture for the open room.
    pub(super) fn pick_room_picture(&mut self, cx: &mut Context<Self>) {
        if let Some(target) = self.chat.read(cx).active_conversation.clone() {
            self.pick_picture_of(target, cx);
        }
    }

    /// Lets the user pick a picture for a room or a space.
    pub(super) fn pick_picture_of(&mut self, target: ConversationId, cx: &mut Context<Self>) {
        let picked = crate::pick_file(&self.hooks, "Use as picture", cx);
        cx.spawn(async move |this, cx| {
            let path = match picked.await {
                Ok(Some(path)) => path,
                Ok(None) => return,
                Err(e) => {
                    let _ = this.update(cx, |this, cx| {
                        this.chat.update(cx, |chat, cx| {
                            chat.error = Some(format!("Could not open the picture: {e:#}"));
                            cx.notify();
                        })
                    });
                    return;
                }
            };
            let _ = this.update(cx, |this, cx| {
                this.chat.update(cx, |chat, _| {
                    chat.send_active(caelum_core::RoomCommand::SetRoomAvatar {
                        conversation: target,
                        path: Some(path),
                    })
                })
            });
        })
        .detach();
    }

    /// The level typed for a member, if the user may give it.
    fn typed_level(&self, cx: &gpui::App) -> Option<i64> {
        let own = self.chat.read(cx).open_details()?.room.as_ref()?.own_power;
        let level = self.rooms.level.read(cx).value().trim().parse().ok()?;
        (level <= own).then_some(level)
    }

    /// Gives the member being changed the level typed for them.
    pub(super) fn set_member_level(&mut self, cx: &mut Context<Self>) {
        let Some(level) = self.typed_level(cx) else {
            return;
        };
        let Some(Confirm::SetLevel { user }) = self.open.confirm.take() else {
            return;
        };
        self.command(cx, |conversation| caelum_core::RoomCommand::SetPowerLevel {
            conversation,
            user,
            level,
        });
        cx.notify();
    }

    /// Asks which level a member gets.
    fn render_level_entry(
        &self,
        palette: &Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> gpui::Div {
        div()
            .flex()
            .flex_col()
            .gap_3()
            .p_3()
            .rounded(px(10.))
            .bg(palette.muted)
            .child(text_field(
                "member-level",
                "Level",
                &self.rooms.level,
                palette,
                window,
                cx,
            ))
            .child(div().t_meta().text_color(palette.muted_foreground).child(
                "A whole number, up to your own level. Moderators usually have 50, admins 100.",
            ))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        button(
                            "member-level-cancel",
                            "Cancel",
                            ButtonKind::Outline,
                            palette,
                            cx.listener(|this, _, _, cx| {
                                this.open.confirm = None;
                                cx.notify();
                            }),
                        )
                        .flex_1(),
                    )
                    .child(
                        button(
                            "member-level-set",
                            "Set level",
                            ButtonKind::Primary,
                            palette,
                            cx.listener(|this, _, _, cx| this.set_member_level(cx)),
                        )
                        .disabled(self.typed_level(cx).is_none())
                        .flex_1(),
                    ),
            )
    }

    /// What the user may do about a member of the room: write to them,
    /// ignore or report them, and, as a moderator, change their role,
    /// remove or ban them.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_member_actions(
        &self,
        member: &Member,
        own_id: &str,
        settings: Option<&RoomSettings>,
        ignored: bool,
        palette: &Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> gpui::Div {
        let own = member.id == own_id;
        let can = self.chat.read(cx).capabilities();
        let user = member.id.clone();
        let name = member.name.clone();
        // The labels under the member's name, not the chips' edges.
        let mut actions = word_chip_row();
        if self.open.confirm
            == Some(Confirm::SetLevel {
                user: member.id.clone(),
            })
        {
            return self.render_level_entry(palette, window, cx);
        }
        let confirming = self.open.confirm.clone().filter(|c| match c {
            Confirm::Kick { user, .. } | Confirm::Ban { user, .. } => user == &member.id,
            _ => false,
        });
        if let Some(confirm) = confirming {
            let (question, label, ban) = match &confirm {
                Confirm::Ban { name, .. } => (
                    format!("Ban {name}? They are removed and cannot join again until unbanned."),
                    "Ban",
                    true,
                ),
                Confirm::Kick { name, .. } => (
                    format!("Remove {name}? They can join again."),
                    "Remove",
                    false,
                ),
                _ => unreachable!(),
            };
            return div()
                .flex()
                .flex_col()
                .gap_3()
                .p_3()
                .rounded(px(10.))
                .bg(palette.destructive.opacity(0.1))
                .child(
                    div()
                        .t_small()
                        .text_color(palette.foreground)
                        .child(question),
                )
                .child(text_field(
                    "member-reason",
                    "Reason",
                    &self.rooms.reason,
                    palette,
                    window,
                    cx,
                ))
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(
                            button(
                                "member-confirm-cancel",
                                "Cancel",
                                ButtonKind::Outline,
                                palette,
                                cx.listener(|this, _, _, cx| {
                                    this.open.confirm = None;
                                    cx.notify();
                                }),
                            )
                            .flex_1(),
                        )
                        .child(
                            button(
                                "member-confirm",
                                label,
                                ButtonKind::Danger,
                                palette,
                                cx.listener(move |this, _, window, cx| {
                                    let reason =
                                        this.rooms.reason.read(cx).value().trim().to_owned();
                                    let reason = (!reason.is_empty()).then_some(reason);
                                    let user = user.clone();
                                    this.command(cx, |conversation| {
                                        if ban {
                                            caelum_core::BackendCommand::Room(
                                                caelum_core::RoomCommand::Ban {
                                                    conversation,
                                                    user,
                                                    reason,
                                                },
                                            )
                                        } else {
                                            caelum_core::BackendCommand::Room(
                                                caelum_core::RoomCommand::Kick {
                                                    conversation,
                                                    user,
                                                    reason,
                                                },
                                            )
                                        }
                                    });
                                    this.open.confirm = None;
                                    this.open.member = None;
                                    this.rooms
                                        .reason
                                        .update(cx, |input, cx| input.set_value("", window, cx));
                                    cx.notify();
                                }),
                            )
                            .flex_1(),
                        ),
                );
        }
        // Someone who only reads asked a moderator to let them write.
        if member.membership == Membership::AsksToWrite {
            for (allow, label, glyph) in [
                (true, "Let them write", Icon::Check),
                (false, "Decline", Icon::X),
            ] {
                let user = user.clone();
                actions = actions.child(
                    action_chip(
                        format!("member-write-{allow}-{user}"),
                        label,
                        Some(icon(glyph, 14., palette.foreground)),
                        palette,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let user = user.clone();
                        this.command(cx, |conversation| {
                            caelum_core::RoomCommand::AnswerAskToWrite {
                                conversation,
                                user,
                                allow,
                            }
                        });
                        this.open.member = None;
                    })),
                );
            }
        }
        // Someone asking to join is let in with an invitation, or
        // declined by removing them, which they may ask again after.
        if member.membership == Membership::Knocking {
            let can_invite = self
                .chat
                .read(cx)
                .open_details()
                .is_some_and(|d| d.can_invite);
            if can_invite {
                let user = user.clone();
                actions = actions.child(
                    action_chip(
                        format!("member-let-in-{user}"),
                        "Let in",
                        Some(icon(Icon::UserPlus, 14., palette.foreground)),
                        palette,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let address = user.clone();
                        this.command(cx, |conversation| caelum_core::RoomCommand::Invite {
                            conversation,
                            address,
                        });
                        this.open.member = None;
                    })),
                );
            }
            if settings.is_some_and(|s| s.can_kick(member.power)) {
                let user = user.clone();
                actions = actions.child(
                    action_chip(
                        format!("member-decline-{user}"),
                        "Decline",
                        Some(icon(Icon::UserMinus, 14., palette.destructive)),
                        palette,
                    )
                    .text_color(palette.destructive)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let user = user.clone();
                        this.command(cx, |conversation| caelum_core::RoomCommand::Kick {
                            conversation,
                            user,
                            reason: None,
                        });
                        this.open.member = None;
                    })),
                );
            }
            if !can_invite && !settings.is_some_and(|s| s.can_kick(member.power)) {
                actions = actions.child(
                    div()
                        .px_2()
                        .t_small()
                        .text_color(palette.muted_foreground)
                        .child("A member with the right to invite can let them in."),
                );
            }
            return actions;
        }
        if member.membership == Membership::Banned {
            if let Some(settings) = settings.filter(|s| s.own_power >= s.ban_power) {
                let _ = settings;
                actions = actions.child(
                    action_chip(
                        format!("member-unban-{user}"),
                        "Unban",
                        Some(icon(Icon::Ban, 14., palette.foreground)),
                        palette,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let user = user.clone();
                        this.command(cx, |conversation| caelum_core::RoomCommand::Unban {
                            conversation,
                            user,
                        });
                        this.open.member = None;
                    })),
                );
            }
            return actions;
        }
        if !own {
            // An XMPP occupant's address is the room's, with their
            // nickname: a private chat through the room, not a contact.
            {
                let id = member.id.clone();
                actions = actions.child(
                    action_chip(
                        format!("member-message-{id}"),
                        if can.messages_through_room {
                            "Private message"
                        } else {
                            "Message"
                        },
                        Some(icon(Icon::MessageCircle, 14., palette.foreground)),
                        palette,
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let id = id.clone();
                        this.open.show_details = false;
                        this.open.member = None;
                        this.leave_timeline(window, cx);
                        this.chat.update(cx, |chat, _| chat.add_contact(id));
                        cx.notify();
                    })),
                );
            }
            let id = member.id.clone();
            actions = actions.child(
                action_chip(
                    format!("member-ignore-{id}"),
                    ignore_label(can.blocks_on_server, ignored),
                    Some(icon(
                        if ignored { Icon::Eye } else { Icon::EyeOff },
                        14.,
                        palette.foreground,
                    )),
                    palette,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    let user = id.clone();
                    this.chat.update(cx, |chat, _| {
                        chat.send_active(caelum_core::AccountCommand::SetIgnored {
                            user,
                            ignored: !ignored,
                        })
                    });
                })),
            );
            let id = member.id.clone();
            let shown = member.name.clone();
            actions = actions.child(
                action_chip(
                    format!("member-report-{id}"),
                    "Report",
                    Some(icon(Icon::Flag, 14., palette.foreground)),
                    palette,
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.start_report(ReportTarget::User(id.clone()), shown.clone(), window, cx)
                })),
            );
        }
        if let Some(settings) = settings {
            // The usual roles, each the user may give.
            if member.power != OWNER_POWER && settings.can_change_power_of(member.power, own) {
                for (level, label) in [
                    (100, "Make admin"),
                    (50, "Make moderator"),
                    (0, "Make member"),
                ] {
                    // Only an XMPP room's owners make admins.
                    if member.power == level
                        || level > settings.own_power
                        || (!can.gives_own_rank && level == settings.own_power)
                    {
                        continue;
                    }
                    let user = member.id.clone();
                    actions = actions.child(
                        action_chip(
                            format!("member-power-{level}-{user}"),
                            label,
                            Some(icon(Icon::UserCog, 14., palette.foreground)),
                            palette,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let user = user.clone();
                            this.command(cx, |conversation| {
                                caelum_core::RoomCommand::SetPowerLevel {
                                    conversation,
                                    user,
                                    level,
                                }
                            })
                        })),
                    );
                }
                // An XMPP room has only its ranks.
                if can.room_settings {
                    let (user, power) = (member.id.clone(), member.power);
                    actions = actions.child(
                        action_chip(
                            format!("member-level-{user}"),
                            "Other level",
                            Some(icon(Icon::UserCog, 14., palette.foreground)),
                            palette,
                        )
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.open.confirm = Some(Confirm::SetLevel { user: user.clone() });
                                this.rooms.level.update(cx, |input, cx| {
                                    input.set_value(power.to_string(), window, cx);
                                    input.focus(window, cx);
                                });
                                cx.notify();
                            },
                        )),
                    );
                }
            }
            // Moderators and above always write.
            if !own
                && settings.can_give_voice
                && member.power == 0
                && member.membership == Membership::Joined
            {
                let voice = member.only_reads;
                let user = member.id.clone();
                let (label, glyph) = match voice {
                    true => ("Let them write", Icon::Check),
                    false => ("Only let them read", Icon::EyeOff),
                };
                actions = actions.child(
                    action_chip(
                        format!("member-voice-{user}"),
                        label,
                        Some(icon(glyph, 14., palette.foreground)),
                        palette,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let user = user.clone();
                        this.command(cx, |conversation| caelum_core::RoomCommand::SetVoice {
                            conversation,
                            user,
                            voice,
                        })
                    })),
                );
            }
            if !own && settings.can_kick(member.power) {
                let (user, name) = (member.id.clone(), name.clone());
                actions = actions.child(
                    action_chip(
                        format!("member-kick-{user}"),
                        "Remove",
                        Some(icon(Icon::UserMinus, 14., palette.destructive)),
                        palette,
                    )
                    .text_color(palette.destructive)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.open.confirm = Some(Confirm::Kick {
                            user: user.clone(),
                            name: name.clone(),
                        });
                        cx.notify();
                    })),
                );
            }
            if !own && settings.can_ban(member.power) {
                let (user, name) = (member.id.clone(), name);
                actions = actions.child(
                    action_chip(
                        format!("member-ban-{user}"),
                        "Ban",
                        Some(icon(Icon::Ban, 14., palette.destructive)),
                        palette,
                    )
                    .text_color(palette.destructive)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.open.confirm = Some(Confirm::Ban {
                            user: user.clone(),
                            name: name.clone(),
                        });
                        cx.notify();
                    })),
                );
            }
        }
        actions
    }

    /// Over the timeline: that the room was replaced, and its latest pinned
    /// message.
    pub(super) fn render_room_banners(
        &self,
        settings: Option<&RoomSettings>,
        palette: &Palette,
        cx: &Context<Self>,
    ) -> Vec<AnyElement> {
        let Some(settings) = settings else {
            return Vec::new();
        };
        let mut banners = Vec::new();
        if let Some((_, reason)) = &settings.successor {
            let text = match reason.as_deref().map(str::trim).filter(|r| !r.is_empty()) {
                Some(reason) => format!("This room was replaced by a new one: {reason}"),
                None => "This room was replaced by a new one. New messages go there.".to_owned(),
            };
            banners.push(
                notice(
                    Tone::Action,
                    Icon::CircleArrowUp,
                    text,
                    vec![
                        button(
                            "go-successor",
                            "Go to the new room",
                            ButtonKind::Primary,
                            palette,
                            cx.listener(|this, _, _, cx| {
                                this.command(cx, caelum_core::RoomCommand::OpenSuccessor)
                            }),
                        )
                        .into_any_element(),
                    ],
                    palette,
                )
                .into_any_element(),
            );
        }
        let pinned = self.chat.read(cx).open_pinned();
        let latest = settings
            .pinned
            .iter()
            .rev()
            .find_map(|id| pinned.iter().find(|m| m.event_id.as_deref() == Some(id)));
        if let Some(latest) = latest {
            let shown = latest.clone();
            let count = settings.pinned.len();
            banners.push(
                div()
                    .id("pinned-banner")
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_4()
                    .py_2()
                    .flex_none()
                    .border_b_1()
                    .border_color(palette.border)
                    .bg(palette.surface)
                    .cursor_pointer()
                    .hover_fade(palette.surface, palette.accent)
                    .on_click(
                        cx.listener(move |this, _, window, cx| {
                            this.show_pinned(&shown, window, cx)
                        }),
                    )
                    .child(icon(Icon::Pin, 18., palette.brand))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .t_meta()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.brand)
                                    .child(match count {
                                        1 => "Pinned message".to_owned(),
                                        n => format!("Pinned message (1 of {n})"),
                                    }),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .t_small()
                                    .text_color(palette.foreground)
                                    .child(format!("{}: {}", latest.sender_name, latest.preview())),
                            ),
                    )
                    .into_any_element(),
            );
        }
        banners
    }

    /// The dialog that asks why the user reports something.
    pub(super) fn render_report_dialog(
        &self,
        palette: &Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let (target, what) = self.rooms.report.as_ref()?;
        let blocks = self.chat.read(cx).capabilities().blocks_on_server;
        let title = match target {
            ReportTarget::Message { .. } => "Report message".to_owned(),
            ReportTarget::Room(_) => format!("Report {what}"),
            ReportTarget::User(_) => format!("Report {what}"),
        };
        // XMPP servers take a report as part of blocking the sender.
        let text = match target {
            ReportTarget::Message { .. } if blocks => format!(
                "Tell your server about this message from {what}, and block them. Your \
                 server sees your reason."
            ),
            ReportTarget::User(_) if blocks => format!(
                "Tell your server about {what}, and block them. Your server sees your reason."
            ),
            _ => match target {
                ReportTarget::Message { .. } => format!(
                    "Tell your server's administrators about this message from {what}. They see \
                 the message and your reason."
                ),
                ReportTarget::Room(_) => {
                    "Tell your server's administrators about this room. They see your reason."
                        .to_owned()
                }
                ReportTarget::User(_) => {
                    format!("Tell your server's administrators about {what}. They see your reason.")
                }
            },
        };
        let overlay = div()
            .id("report-overlay")
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center();
        Some(
            self.hooks
                .pad_dialog(overlay, 16.)
                .bg(gpui::black().opacity(0.5))
                .occlude()
                .child(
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
                        .child(div().t_title().text_color(palette.foreground).child(title))
                        .child(
                            div()
                                .t_small()
                                .text_color(palette.muted_foreground)
                                .child(text),
                        )
                        .child(text_field(
                            "report-reason",
                            "Reason",
                            &self.rooms.report_reason,
                            palette,
                            window,
                            cx,
                        ))
                        .child(
                            div()
                                .flex()
                                .justify_end()
                                .gap_2()
                                .child(button(
                                    "report-cancel",
                                    "Cancel",
                                    ButtonKind::Ghost,
                                    palette,
                                    cx.listener(|this, _, _, cx| {
                                        this.rooms.report = None;
                                        cx.notify();
                                    }),
                                ))
                                .child(button(
                                    "report-send",
                                    "Report",
                                    ButtonKind::Danger,
                                    palette,
                                    cx.listener(|this, _, window, cx| this.send_report(window, cx)),
                                )),
                        ),
                )
                .into_any_element(),
        )
    }
}

/// A text field with a button that submits it.
#[allow(clippy::too_many_arguments)]
pub(super) fn field_row(
    id: &'static str,
    label: &'static str,
    input: &Entity<InputState>,
    action: &'static str,
    palette: &Palette,
    window: &Window,
    cx: &Context<CaelumApp>,
    submit: impl Fn(&mut CaelumApp, &mut Window, &mut Context<CaelumApp>) + 'static,
) -> gpui::Div {
    div()
        .flex()
        .items_end()
        .gap_2()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(text_field(id, label, input, palette, window, cx)),
        )
        .child(
            button(
                format!("{id}-submit"),
                action,
                ButtonKind::Secondary,
                palette,
                cx.listener(move |this, _, window, cx| submit(this, window, cx)),
            )
            .min_w(px(crate::widgets::FIELD_ACTION_WIDTH)),
        )
}

/// A question with a button that does what it asks and one that does not.
pub(super) fn confirm_box(
    question: &'static str,
    action: &'static str,
    danger: bool,
    palette: &Palette,
    cx: &Context<CaelumApp>,
    confirm: impl Fn(&mut CaelumApp, &mut Context<CaelumApp>) + 'static,
) -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .gap_3()
        .p_3()
        .rounded(px(10.))
        .bg(if danger {
            palette.destructive.opacity(0.1)
        } else {
            palette.brand_wash
        })
        .child(
            div()
                .t_small()
                .text_color(palette.foreground)
                .child(question),
        )
        .child(
            div()
                .flex()
                .gap_2()
                .child(
                    button(
                        format!("{action}-cancel"),
                        "Cancel",
                        ButtonKind::Outline,
                        palette,
                        cx.listener(|this, _, _, cx| {
                            this.open.confirm = None;
                            cx.notify();
                        }),
                    )
                    .flex_1(),
                )
                .child(
                    button(
                        format!("{action}-confirm"),
                        action,
                        if danger {
                            ButtonKind::Danger
                        } else {
                            ButtonKind::Primary
                        },
                        palette,
                        cx.listener(move |this, _, _, cx| {
                            confirm(this, cx);
                            cx.notify();
                        }),
                    )
                    .flex_1(),
                ),
        )
}

/// How high a chip that filters the list is.
const FILTER: f32 = 26.;

impl CaelumApp {
    /// Chips over an account's list that show only some of it: unread, one
    /// of the user's groups, low priority. Where conversations cannot be
    /// marked unread (XMPP), only once there are groups. Favourites have a
    /// section of the list instead.
    pub(super) fn render_list_filter(
        &self,
        account: &crate::state::Account,
        chosen: &crate::state::ListFilter,
        palette: &Palette,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        use crate::state::ListFilter;
        let organize = account.protocol.capabilities().organize;
        let tags = self.chat.read(cx).tags();
        if account.conversations.items().is_empty()
            || !organize && tags.is_empty() && *chosen == ListFilter::All
        {
            return None;
        }
        let any_low = account.conversations.items().iter().any(|c| c.low_priority);
        let mut filters = vec![
            (ListFilter::All, "All".to_owned()),
            (ListFilter::Unread, "Unread".to_owned()),
        ];
        filters.extend(
            tags.into_iter()
                .map(|tag| (ListFilter::Tag(tag.clone()), tag)),
        );
        if any_low || *chosen == ListFilter::LowPriority {
            filters.push((ListFilter::LowPriority, "Low priority".to_owned()));
        }
        // It clips what it scrolls, so what a finger reaches past the chips
        // is inside it.
        let reach = reach(FILTER);
        let mut row = div()
            .id("list-filters")
            .flex()
            .gap(px(2.))
            .py(reach)
            .my(-reach)
            .overflow_x_scroll();
        for (ix, (filter, label)) in filters.into_iter().enumerate() {
            let on = filter == *chosen;
            row = row.child(
                crate::widgets::Button::new(("list-filter-chip", ix))
                    .accessibility_label(label.clone())
                    .selected(on)
                    .flex()
                    .flex_none()
                    .items_center()
                    .px_2()
                    .rounded(px(6.))
                    .t_small()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(if on {
                        palette.foreground
                    } else {
                        palette.muted_foreground
                    })
                    .cursor_pointer()
                    .hover_fade(
                        if on {
                            palette.fill_selected
                        } else {
                            gpui::transparent_black()
                        },
                        if on {
                            palette.fill_selected
                        } else {
                            palette.fill_hover
                        },
                    )
                    .tap_height(FILTER)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let filter = filter.clone();
                        this.chat
                            .update(cx, |chat, cx| chat.set_list_filter(filter, cx));
                    }))
                    .child(div().max_w(px(140.)).truncate().child(label)),
            );
        }
        Some(row.into_any_element())
    }
}

/// Puts `address` in place of the partial last one in `input`, ready for
/// another after it.
pub(super) fn complete_address(
    input: &Entity<InputState>,
    address: &str,
    window: &mut Window,
    cx: &mut Context<CaelumApp>,
) {
    let typed = input.read(cx).value().to_string();
    let value = with_last_replaced(&typed, address);
    input.update(cx, |input, cx| {
        input.set_value(value, window, cx);
        input.focus(window, cx);
    });
}

/// `typed` with its last address, after a comma or space, replaced by
/// `address`.
fn with_last_replaced(typed: &str, address: &str) -> String {
    let start = typed
        .rfind(|c: char| c == ',' || c.is_whitespace())
        .map_or(0, |ix| ix + 1);
    let kept = typed[..start].trim_end();
    if kept.is_empty() {
        address.to_owned()
    } else if kept.ends_with(',') {
        format!("{kept} {address}")
    } else {
        format!("{kept}, {address}")
    }
}

/// What stops someone's messages is called ignoring on Matrix and blocking
/// on XMPP, where the server drops them.
pub(super) fn ignore_label(blocks: bool, ignored: bool) -> &'static str {
    match (blocks, ignored) {
        (false, false) => "Ignore",
        (false, true) => "Stop ignoring",
        (true, false) => "Block",
        (true, true) => "Unblock",
    }
}

#[cfg(test)]
mod tests {
    use super::with_last_replaced;

    #[test]
    fn picking_a_person_completes_the_address_being_typed() {
        assert_eq!(with_last_replaced("ali", "@alice:x.org"), "@alice:x.org");
        assert_eq!(
            with_last_replaced("@bob:x.org, ali", "@alice:x.org"),
            "@bob:x.org, @alice:x.org"
        );
        assert_eq!(
            with_last_replaced("@bob:x.org ali", "@alice:x.org"),
            "@bob:x.org, @alice:x.org"
        );
    }
}
