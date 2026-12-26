// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! The people in a group chat, in its details: who they are, what may be
//! done to them, and inviting more.

use std::ops::Range;

use caelum_core::{Member, Membership, Protocol};
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, Context, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div,
};

use super::{CaelumApp, Detail, Info, action_chip};
use crate::icons::{Icon, icon};
use crate::layout::{Edge as _, word_chip_row};
use crate::theme::{Palette, Type as _};
use crate::widgets::{RowsInSight, avatar_or_image, rows_in_sight, tag};
use crate::zoom::px;

/// Members listed before "Show all".
const MEMBERS_SHOWN: usize = 30;
/// The height of a member's row: their picture, or their name and the line
/// under it, with room around.
const MEMBER_ROW: f32 = 40.;

impl CaelumApp {
    /// Who is in it.
    pub(super) fn render_people(
        &self,
        info: &Info,
        window: &Window,
        cx: &Context<Self>,
    ) -> gpui::Div {
        let palette = info.palette;
        let muted = palette.muted_foreground;
        let members = self.chat.read(cx).open_members();
        let ignored = self
            .chat
            .read(cx)
            .active()
            .map(|a| a.ignored.clone())
            .unwrap_or_default();
        let mut list = div().flex().flex_col().gap_1();
        match members {
            None => {
                list = list.child(div().t_small().text_color(muted).child("Loading…"));
            }
            Some(all) => {
                let shown = if self.open.all_members {
                    all.len()
                } else {
                    MEMBERS_SHOWN
                };
                let actions = info.protocol.capabilities().members_before_joining
                    // XMPP rooms have actions once joined.
                    || info.room().is_some();
                let chosen = self.open.member.as_ref();
                for run in runs(all, shown, chosen) {
                    list = list
                        .children(run.heading.map(|(heading, first)| {
                            div()
                                .when(!first, |d| d.pt_2())
                                .t_meta()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(muted)
                                .child(heading)
                        }))
                        .child(self.render_info_members(run.members, actions, cx))
                        .children(run.chosen.map(|member| {
                            div().pl(px(40.)).pb_2().child(self.render_member_actions(
                                member,
                                &self.own_id(cx),
                                info.room(),
                                ignored.contains(&member.id),
                                palette,
                                window,
                                cx,
                            ))
                        }));
                }
                if all.len() > MEMBERS_SHOWN && !self.open.all_members {
                    list = list.child(
                        word_chip_row().pt_1().child(
                            action_chip(
                                "info-all-members".into(),
                                "Show everyone",
                                Some(icon(Icon::ChevronDown, 14., palette.foreground)),
                                palette,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.open.all_members = true;
                                cx.notify();
                            })),
                        ),
                    );
                }
            }
        }
        info.section(people_title(members).into())
            .child(list)
            .when(info.details.is_some_and(|d| d.can_invite), |d| {
                d.children(self.render_invite(info, window, cx))
            })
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
        let role = member.role();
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
                                .child(member.name.clone()),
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
        let field = self.render_detail_field(
            info,
            "invite",
            label,
            &self.fields.invite,
            "Invite",
            Detail::Invite,
            window,
            cx,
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

/// Members listed one right under the other.
#[derive(Debug, Default, PartialEq)]
struct Run<'a> {
    /// The heading over them, and whether it is the list's first.
    heading: Option<(&'static str, bool)>,
    /// Their places among all.
    members: Vec<usize>,
    /// The last of them, where what may be done to them shows below.
    chosen: Option<&'a Member>,
}

/// The first `shown` of `all`, and the `chosen` one wherever they are.
/// Requests to join or write come first, then the members, then those
/// banned, each under its own heading but the members when nothing comes
/// before them.
fn runs<'a>(all: &'a [Member], shown: usize, chosen: Option<&String>) -> Vec<Run<'a>> {
    let mut runs: Vec<Run> = Vec::new();
    let mut group = None;
    for (ix, member) in all.iter().enumerate() {
        let is_chosen = chosen == Some(&member.id);
        if ix >= shown && !is_chosen {
            continue;
        }
        let heading = heading_of(member.membership);
        if group != Some(heading) {
            let first = group.is_none();
            runs.push(Run {
                heading: (!first || heading != "Members").then_some((heading, first)),
                ..Run::default()
            });
            group = Some(heading);
        } else if runs.last().is_some_and(|run| run.chosen.is_some()) {
            runs.push(Run::default());
        }
        if let Some(run) = runs.last_mut() {
            run.members.push(ix);
            run.chosen = is_chosen.then_some(member);
        }
    }
    runs
}

/// How many are in it. Those asking to join are not members yet.
fn people_title(members: Option<&[Member]>) -> String {
    let count = members.map(|list| {
        list.iter()
            .filter(|m| m.membership != Membership::Knocking)
            .count()
    });
    match count {
        Some(1) => "1 member".to_owned(),
        Some(n) => format!("{n} members"),
        None => "Members".to_owned(),
    }
}

/// The heading a member is listed under.
fn heading_of(membership: Membership) -> &'static str {
    match membership {
        Membership::Knocking => "Requests to join",
        Membership::AsksToWrite => "Requests to write",
        Membership::Banned => "Banned",
        _ => "Members",
    }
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
    fn those_asking_to_join_are_not_counted() {
        let ana = member("@ana:example.org", "Ana", Membership::Joined);
        let bo = member("@bo:example.org", "Bo", Membership::Knocking);
        assert_eq!(people_title(None), "Members");
        assert_eq!(people_title(Some(&[ana.clone(), bo])), "1 member");
        assert_eq!(people_title(Some(&[ana.clone(), ana])), "2 members");
    }

    #[test]
    fn members_are_split_by_headings_and_the_chosen_one() {
        let all: Vec<Member> = [
            ("k", Membership::Knocking),
            ("a", Membership::Joined),
            ("b", Membership::Joined),
            ("c", Membership::Joined),
            ("x", Membership::Banned),
        ]
        .map(|(id, membership)| member(id, id, membership))
        .to_vec();
        let run = |heading, members: &[usize], chosen| Run {
            heading,
            members: members.to_vec(),
            chosen,
        };
        assert_eq!(
            runs(&all, 5, Some(&"b".to_owned())),
            [
                run(Some(("Requests to join", true)), &[0], None),
                run(Some(("Members", false)), &[1, 2], Some(&all[2])),
                run(None, &[3], None),
                run(Some(("Banned", false)), &[4], None),
            ]
        );
        // Members alone need no heading; one further down is added.
        assert_eq!(
            runs(&all[1..], 1, Some(&"c".to_owned())),
            [run(None, &[0, 2], Some(&all[3]))]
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
