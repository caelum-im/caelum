// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Who is in the open group chat, beside it on wide windows, grouped by
//! what they may do.

use std::rc::Rc;

use crate::theme::space;
use crate::zoom::px;
use caelum_core::{Member, Membership};
use gpui::{
    AnyElement, Context, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _, size,
};
use gpui_base::v_virtual_list;

use super::{CaelumApp, MEMBERS_WIDTH};
use crate::theme::{Palette, Type as _};
use crate::widgets::avatar_or_image;

/// The groups, in the order they show.
const GROUPS: [&str; 4] = ["Admins", "Moderators", "Members", "Invited"];

fn group_of(member: &Member) -> Option<usize> {
    match member.membership {
        Membership::Banned | Membership::Knocking => None,
        Membership::Invited => Some(3),
        Membership::Joined if member.power >= 100 => Some(0),
        Membership::Joined if member.power >= 50 => Some(1),
        Membership::Joined | Membership::AsksToWrite => Some(2),
    }
}

/// A row of the list.
enum Row {
    /// Over a group: its name and how many are in it, or only some room
    /// where everyone is in the same one.
    Group(Option<(usize, usize)>),
    /// A member, by their place among all, and whether they are invited.
    Person(usize, bool),
}

impl Row {
    fn height(&self) -> f32 {
        match self {
            Self::Group(Some(_)) => 36.,
            Self::Group(None) => 12.,
            Self::Person(..) => 42.,
        }
    }
}

fn rows(all: &[Member]) -> Vec<Row> {
    let mut groups: [Vec<usize>; GROUPS.len()] = Default::default();
    for (ix, member) in all.iter().enumerate() {
        if let Some(group) = group_of(member) {
            groups[group].push(ix);
        }
    }
    // A label for everyone else only where other groups show.
    let grouped = (0..GROUPS.len()).any(|g| g != 2 && !groups[g].is_empty());
    let mut rows = Vec::with_capacity(all.len() + GROUPS.len());
    for (group, people) in groups.into_iter().enumerate() {
        if people.is_empty() {
            continue;
        }
        rows.push(Row::Group(grouped.then_some((group, people.len()))));
        rows.extend(people.into_iter().map(|ix| Row::Person(ix, group == 3)));
    }
    rows
}

impl CaelumApp {
    pub(super) fn render_members(
        &self,
        palette: &Palette,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let members = self.chat.read(cx).open_members();
        let title = match members {
            Some(all) => {
                let joined = all
                    .iter()
                    .filter(|m| {
                        matches!(m.membership, Membership::Joined | Membership::AsksToWrite)
                    })
                    .count();
                match joined {
                    1 => "1 member".to_owned(),
                    _ => format!("{joined} members"),
                }
            }
            None => "Members".to_owned(),
        };
        let list = match members {
            None => div()
                .flex_1()
                .px_4()
                .pt_4()
                .t_small()
                .text_color(palette.muted_foreground)
                .child("Loading members…")
                .into_any_element(),
            Some(all) => {
                let rows = Rc::new(rows(all));
                let sizes = Rc::new(
                    rows.iter()
                        .map(|row| size(px(MEMBERS_WIDTH), px(row.height())))
                        .collect::<Vec<_>>(),
                );
                // Only the rows in sight are built: a room can have many
                // thousands of members.
                v_virtual_list(
                    cx.entity(),
                    "member-list",
                    sizes,
                    move |this, range, _, cx| {
                        let palette = Palette::get(cx);
                        range
                            .filter_map(|ix| this.render_member_row(rows.get(ix)?, &palette, cx))
                            .collect::<Vec<_>>()
                    },
                )
                .flex_1()
                .pb_3()
                .into_any_element()
            }
        };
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
                    .h(px(space::HEADER))
                    .px_4()
                    .border_b_1()
                    .border_color(palette.border)
                    .t_name()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette.foreground)
                    .child(title),
            )
            .child(list)
            .into_any_element()
    }

    fn render_member_row(
        &self,
        row: &Row,
        palette: &Palette,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let line = div().w_full().h(px(row.height())).px_2();
        let (ix, invited) = match *row {
            Row::Group(label) => {
                return Some(
                    line.child(
                        div()
                            .flex()
                            .items_end()
                            .size_full()
                            .px_2()
                            .pb(px(4.))
                            .t_meta()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette.muted_foreground)
                            .children(
                                label.map(|(group, count)| format!("{} — {count}", GROUPS[group])),
                            ),
                    )
                    .into_any_element(),
                );
            }
            Row::Person(ix, invited) => (ix, invited),
        };
        let chat = self.chat.read(cx);
        let account = chat.active()?;
        let member = chat.open_members()?.get(ix)?;
        let you = member.id == account.user_id;
        let id = member.id.clone();
        let hover = palette.fill_hover;
        Some(
            line.child(
                div()
                    .id(("member", ix))
                    .flex()
                    .items_center()
                    .gap_2()
                    .size_full()
                    .px_2()
                    .rounded(px(6.))
                    .when(invited, |d| d.opacity(0.6))
                    // Opens their actions in the room's details.
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.show_member(id.clone(), window, cx)
                    }))
                    .child(avatar_or_image(
                        account.shown_avatar(member.avatar.as_deref()),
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
            )
            .into_any_element(),
        )
    }

    /// The room's details, with `member`'s actions open.
    pub(super) fn show_member(
        &mut self,
        member: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.open.show_details {
            self.toggle_details(window, cx);
        }
        self.open.member = Some(member);
        self.open.confirm = None;
        cx.notify();
    }
}
