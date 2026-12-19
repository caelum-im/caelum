//! Who is in the open group chat, beside it on wide windows, grouped by
//! what they may do.

use anemo_core::{Member, Membership, Protocol};
use gpui::{
    AnyElement, Context, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _, px,
};

use super::sidebar::HEADER_HEIGHT;
use super::{AnemoApp, MEMBERS_WIDTH};
use crate::theme::{Palette, Type as _};
use crate::widgets::avatar_or_image;

/// The groups, in the order they show.
const GROUPS: [&str; 4] = ["Admins", "Moderators", "Members", "Invited"];

fn group_of(member: &Member) -> Option<usize> {
    match member.membership {
        Membership::Banned => None,
        Membership::Invited => Some(3),
        Membership::Joined if member.power >= 100 => Some(0),
        Membership::Joined if member.power >= 50 => Some(1),
        Membership::Joined => Some(2),
    }
}

impl AnemoApp {
    pub(super) fn render_members(
        &self,
        palette: &Palette,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let chat = self.chat.read(cx);
        let account = chat.active();
        let matrix = account.is_some_and(|a| a.protocol == Protocol::Matrix);
        let own = account.map(|a| a.user_id.clone()).unwrap_or_default();
        let members = chat.open_members();
        let joined = members.map_or(0, |all| {
            all.iter()
                .filter(|m| m.membership == Membership::Joined)
                .count()
        });
        let mut list = div()
            .id("member-list")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px_2()
            .pb_3();
        match members {
            None => {
                list = list.child(
                    div()
                        .px_2()
                        .pt_4()
                        .t_small()
                        .text_color(palette.muted_foreground)
                        .child("Loading members…"),
                );
            }
            Some(all) => {
                // A label for everyone else only where other groups show.
                let grouped = all
                    .iter()
                    .any(|m| group_of(m).is_some_and(|g| g != 2));
                for (group, label) in GROUPS.iter().enumerate() {
                    let people: Vec<(usize, &Member)> = all
                        .iter()
                        .enumerate()
                        .filter(|(_, m)| group_of(m) == Some(group))
                        .collect();
                    if people.is_empty() {
                        continue;
                    }
                    list = list.child(
                        div()
                            .flex()
                            .items_end()
                            .h(px(if grouped || group != 2 { 36. } else { 12. }))
                            .px_2()
                            .pb(px(4.))
                            .t_meta()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette.muted_foreground)
                            .when(grouped || group != 2, |d| {
                                d.child(format!("{label} — {}", people.len()))
                            }),
                    );
                    let invited = group == 3;
                    for (ix, member) in people {
                        let id = member.id.clone();
                        let image = account.and_then(|a| a.avatar_image(member.avatar.as_deref()));
                        let you = member.id == own;
                        list = list.child(
                            div()
                                .id(("member", ix))
                                .flex()
                                .items_center()
                                .gap_2()
                                .h(px(42.))
                                .flex_none()
                                .px_2()
                                .rounded(px(6.))
                                .when(invited, |d| d.opacity(0.6))
                                .when(matrix, |d| {
                                    // Opens their actions in the room's details.
                                    let hover = palette.fill_hover;
                                    d.cursor_pointer().hover(move |s| s.bg(hover)).on_click(
                                        cx.listener(move |this, _, window, cx| {
                                            this.show_member(id.clone(), window, cx)
                                        }),
                                    )
                                })
                                .child(avatar_or_image(
                                    image,
                                    &member.id,
                                    &member.name,
                                    32.,
                                    palette,
                                ))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .t_name()
                                        .text_color(if you {
                                            palette.foreground
                                        } else {
                                            palette.muted_foreground
                                        })
                                        .child(if you {
                                            format!("{} (you)", member.name)
                                        } else {
                                            member.name.clone()
                                        }),
                                ),
                        );
                    }
                }
            }
        }
        div()
            .flex()
            .flex_col()
            .flex_none()
            .w(px(MEMBERS_WIDTH))
            .h_full()
            .bg(palette.sidebar)
            .border_l_1()
            .border_color(palette.border)
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .h(px(HEADER_HEIGHT))
                    .px_4()
                    .border_b_1()
                    .border_color(palette.border)
                    .t_name()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette.foreground)
                    .child(match members {
                        Some(_) if joined == 1 => "1 member".to_owned(),
                        Some(_) => format!("{joined} members"),
                        None => "Members".to_owned(),
                    }),
            )
            .child(list)
            .into_any_element()
    }

    /// The room's details, with `member`'s actions open.
    fn show_member(&mut self, member: String, window: &mut Window, cx: &mut Context<Self>) {
        if !self.show_details {
            self.toggle_details(window, cx);
        }
        self.all_members = true;
        self.rooms.member = Some(member);
        self.rooms.confirm = None;
        cx.notify();
    }
}
