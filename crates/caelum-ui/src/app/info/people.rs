// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! The people in a group chat, in a tab of the side panel: who they are,
//! what may be done to them, and inviting more.

use std::ops::Range;

use caelum_core::{Member, Membership, Protocol};
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, Context, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div,
};

use super::{CaelumApp, Detail, Info, SideTab};
use crate::app::WIDE_LAYOUT;
use crate::layout::Edge as _;
use crate::theme::{Palette, Type as _};
use crate::widgets::{RowsInSight, avatar_or_image, rows_in_sight, tag};
use crate::zoom::px;

/// The height of a member's row: their picture, or their name and the line
/// under it, with room around.
const MEMBER_ROW: f32 = 40.;

impl CaelumApp {
    /// The open group chat's members, for their pane: beside it, or on a
    /// phone in its place.
    pub(in crate::app) fn render_members(
        &self,
        palette: &Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let chat = self.chat.read(cx);
        let account = chat.active()?;
        let conversation = account
            .conversations
            .get(chat.active_conversation.as_ref()?)?;
        let info = Info {
            conversation,
            details: chat.open_details(),
            protocol: account.protocol,
            palette,
        };
        let narrow = crate::zoom::viewport_width(window) < WIDE_LAYOUT;
        let keyboard = self.hooks.keyboard_height();
        let invite = info
            .details
            .is_some_and(|d| d.can_invite)
            .then(|| self.render_invite(&info, window, cx));
        Some(
            div()
                .flex()
                .flex_col()
                .size_full()
                .pb(px(keyboard))
                .when(!narrow, |d| d.border_l_1().border_color(palette.border))
                .bg(palette.sidebar)
                .child(self.render_side_header(SideTab::Members, true, narrow, palette, cx))
                .child(
                    div()
                        .id("members-scroll")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .track_scroll(&self.members_keep.handle)
                        .child(self.members_keep.start())
                        .children(invite.map(|invite| div().px_4().pt_4().children(invite)))
                        .child(self.render_people(&info, window, cx))
                        .child(div().h(px(24.)))
                        .child(self.members_keep.apply(keyboard)),
                )
                .into_any_element(),
        )
    }

    /// Who is in it, under what they may do.
    fn render_people(&self, info: &Info, window: &Window, cx: &Context<Self>) -> gpui::Div {
        let palette = info.palette;
        let muted = palette.muted_foreground;
        let chat = self.chat.read(cx);
        let list = div().flex().flex_col().gap_1().px_4().pt_4();
        let Some(all) = chat.open_members() else {
            return list.child(div().t_small().text_color(muted).child("Loading members…"));
        };
        let ignored = chat.active().map(|a| a.ignored.clone()).unwrap_or_default();
        let actions = info.protocol.capabilities().members_before_joining
            // XMPP rooms have actions once joined.
            || info.room().is_some();
        let own_id = self.own_id(cx);
        list.children(runs(all, self.open.member.as_ref()).into_iter().map(|run| {
            div()
                .flex()
                .flex_col()
                .gap_1()
                .children(run.heading.map(|heading| {
                    div()
                        .when(!heading.first, |d| d.pt_3())
                        .t_meta()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(muted)
                        .child(format!("{} · {}", heading.label, heading.count))
                }))
                .child(self.render_info_members(run.members, actions, cx))
                .children(run.chosen.map(|member| {
                    div().pl(px(40.)).pb_2().child(self.render_member_actions(
                        member,
                        &own_id,
                        info.room(),
                        ignored.contains(&member.id),
                        palette,
                        window,
                        cx,
                    ))
                }))
        }))
    }

    /// Members one under the other, by their places among all.
    fn render_info_members(
        &self,
        members: Vec<usize>,
        actions: bool,
        cx: &Context<Self>,
    ) -> RowsInSight {
        let count = members.len();
        rows_in_sight(
            count,
            px(MEMBER_ROW),
            px(4.),
            cx.processor(move |this, range: Range<usize>, _, cx| {
                let palette = Palette::get(cx);
                members[range]
                    .iter()
                    .map(|&ix| {
                        this.render_info_member(ix, actions, &palette, cx)
                            .unwrap_or_else(|| div().into_any_element())
                    })
                    .collect()
            }),
        )
    }

    fn render_info_member(
        &self,
        ix: usize,
        actions: bool,
        palette: &Palette,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let muted = palette.muted_foreground;
        let chat = self.chat.read(cx);
        let account = chat.active();
        let member = chat.open_members()?.get(ix)?;
        let detail = member_detail(member);
        // What the heading over them does not say.
        let role = member
            .role()
            .filter(|role| !matches!(*role, "Admin" | "Moderator"));
        let name = match account.is_some_and(|a| a.user_id == member.id) {
            true => format!("{} (you)", member.name),
            false => member.name.clone(),
        };
        let id = member.id.clone();
        let row =
            div()
                .id(("info-member", ix))
                .flex()
                .items_center()
                .gap_2()
                .h(px(MEMBER_ROW))
                // The pictures on the section's edge, and
                // the hover fill past it.
                .fill_past_edges()
                .px_2()
                .rounded(px(8.))
                .when(actions, |d| {
                    d.cursor_pointer()
                        .hover(|s| s.bg(palette.accent))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.open.member = if this.open.member.as_ref() == Some(&id) {
                                None
                            } else {
                                Some(id.clone())
                            };
                            this.open.confirm = None;
                            cx.notify();
                        }))
                })
                .child(avatar_or_image(
                    account.and_then(|a| a.shown_avatar(member.avatar.as_deref())),
                    &member.id,
                    &member.name,
                    32.,
                    palette,
                ))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .truncate()
                                .t_name()
                                .text_color(palette.foreground)
                                .child(name),
                        )
                        .children(detail.map(|detail| {
                            div().truncate().t_meta().text_color(muted).child(detail)
                        })),
                )
                .children(role.map(|role| tag(role, palette.muted, palette.muted_foreground)));
        Some(row.into_any_element())
    }

    fn render_invite(&self, info: &Info, window: &Window, cx: &Context<Self>) -> Vec<AnyElement> {
        let protocol = info.protocol;
        let palette = info.palette;
        let can = info.protocol.capabilities();
        let label = match protocol {
            Protocol::Matrix => "Invite by user ID",
            Protocol::Xmpp => "Invite by address",
        };
        let field = crate::app::rooms::field_row(
            "invite",
            label,
            &self.fields.invite,
            "Invite",
            palette,
            window,
            cx,
            |this, window, cx| this.submit_detail(Detail::Invite, window, cx),
        );
        let matches = can.user_directory.then(|| {
            self.render_user_matches(
                &self.fields.invite,
                "invite-match",
                palette,
                cx,
                |this, member, window, cx| {
                    let input = this.fields.invite.clone();
                    crate::app::rooms::complete_address(&input, &member.id, window, cx);
                },
            )
        });
        std::iter::once(field.into_any_element())
            .chain(matches.into_iter().flatten().map(|m| m.into_any_element()))
            .collect()
    }
}

/// What a group of members is listed under.
#[derive(Debug, PartialEq)]
struct Heading {
    label: &'static str,
    /// How many are in the group.
    count: usize,
    /// The list starts with it.
    first: bool,
}

/// Members listed one right under the other.
#[derive(Debug, Default, PartialEq)]
struct Run<'a> {
    heading: Option<Heading>,
    /// Their places among all.
    members: Vec<usize>,
    /// The last of them, where what may be done to them shows below.
    chosen: Option<&'a Member>,
}

/// The groups members are listed in, in their order: first those who wait
/// for an answer.
const GROUPS: [&str; 7] = [
    "Requests to join",
    "Requests to write",
    "Admins",
    "Moderators",
    "Members",
    "Invited",
    "Banned",
];

/// Which of [`GROUPS`] a member is in.
fn group_of(member: &Member) -> usize {
    match member.membership {
        Membership::Knocking => 0,
        Membership::AsksToWrite => 1,
        Membership::Joined if member.power >= 100 => 2,
        Membership::Joined if member.power >= 50 => 3,
        Membership::Joined => 4,
        Membership::Invited => 5,
        Membership::Banned => 6,
    }
}

/// `all` by group, each group in the order they came, and split after the
/// `chosen` one. Members alone need no heading.
fn runs<'a>(all: &'a [Member], chosen: Option<&String>) -> Vec<Run<'a>> {
    let mut groups: [Vec<usize>; GROUPS.len()] = Default::default();
    for (ix, member) in all.iter().enumerate() {
        groups[group_of(member)].push(ix);
    }
    let alone = groups.iter().filter(|g| !g.is_empty()).count() == 1 && !groups[4].is_empty();
    let mut runs: Vec<Run> = Vec::new();
    for (label, members) in GROUPS.into_iter().zip(groups) {
        if members.is_empty() {
            continue;
        }
        let heading = Heading {
            label,
            count: members.len(),
            first: runs.is_empty(),
        };
        let mut run = Run {
            heading: (!alone).then_some(heading),
            ..Run::default()
        };
        for ix in members {
            run.members.push(ix);
            if chosen == Some(&all[ix].id) {
                run.chosen = Some(&all[ix]);
                runs.push(std::mem::take(&mut run));
            }
        }
        if !run.members.is_empty() {
            runs.push(run);
        }
    }
    runs
}

/// How many are in it: those asking to join are not yet, nor those only
/// invited.
pub(super) fn joined(members: &[Member]) -> usize {
    members
        .iter()
        .filter(|m| matches!(m.membership, Membership::Joined | Membership::AsksToWrite))
        .count()
}

/// The line under a member's name, if there is something to say.
fn member_detail(member: &Member) -> Option<String> {
    // An XMPP occupant's address is just the room and nickname.
    let address =
        (!member.id.ends_with(&format!("/{}", member.name))).then_some(member.id.as_str());
    let state = match member.membership {
        Membership::Invited => Some("Invited"),
        Membership::Knocking => Some("Asks to join"),
        Membership::AsksToWrite => Some("Asks to write"),
        Membership::Joined if member.only_reads => Some("Only reads"),
        _ => None,
    };
    let parts: Vec<&str> = address.into_iter().chain(state).collect();
    (!parts.is_empty()).then(|| parts.join(" · "))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn member(id: &str, name: &str, membership: Membership) -> Member {
        Member {
            membership,
            ..Member::new(id, name)
        }
    }

    #[test]
    fn only_those_in_it_are_counted() {
        let ana = member("@ana:example.org", "Ana", Membership::Joined);
        let bo = member("@bo:example.org", "Bo", Membership::Knocking);
        let cy = member("@cy:example.org", "Cy", Membership::Invited);
        assert_eq!(joined(&[ana.clone(), bo, cy]), 1);
        assert_eq!(joined(&[ana.clone(), ana]), 2);
    }

    #[test]
    fn members_are_split_by_headings_and_the_chosen_one() {
        let mut all: Vec<Member> = [
            ("a", Membership::Joined),
            ("b", Membership::Joined),
            ("c", Membership::Joined),
            ("x", Membership::Banned),
            ("k", Membership::Knocking),
        ]
        .map(|(id, membership)| member(id, id, membership))
        .to_vec();
        let heading = |label, count, first| {
            Some(Heading {
                label,
                count,
                first,
            })
        };
        let run = |heading, members: &[usize], chosen| Run {
            heading,
            members: members.to_vec(),
            chosen,
        };
        let chosen = all[1].clone();
        assert_eq!(
            runs(&all, Some(&"b".to_owned())),
            [
                run(heading("Requests to join", 1, true), &[4], None),
                run(heading("Members", 3, false), &[0, 1], Some(&chosen)),
                run(None, &[2], None),
                run(heading("Banned", 1, false), &[3], None),
            ]
        );
        // Members alone need no heading, until one of them is more.
        assert_eq!(runs(&all[..3], None), [run(None, &[0, 1, 2], None)]);
        all[2].power = 100;
        assert_eq!(
            runs(&all[..3], None),
            [
                run(heading("Admins", 1, true), &[2], None),
                run(heading("Members", 2, false), &[0, 1], None),
            ]
        );
    }

    #[test]
    fn a_members_line_leaves_out_what_the_name_says() {
        let occupant = member("room@muc.example.org/Ana", "Ana", Membership::Joined);
        assert_eq!(member_detail(&occupant), None);
        let invited = member("@bo:example.org", "Bo", Membership::Invited);
        assert_eq!(
            member_detail(&invited).as_deref(),
            Some("@bo:example.org · Invited")
        );
        let reads = Member {
            only_reads: true,
            ..occupant
        };
        assert_eq!(member_detail(&reads).as_deref(), Some("Only reads"));
    }
}
