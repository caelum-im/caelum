//! The people in a group chat, in its details: who they are, what may be
//! done to them, and inviting more.

use anemo_core::{Member, Membership, Protocol};
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, Context, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div,
};

use super::{AnemoApp, Detail, Info, action_chip};
use crate::icons::{Icon, icon};
use crate::theme::Type as _;
use crate::widgets::{avatar_or_image, tag};
use crate::zoom::px;

/// Members listed before "Show all".
const MEMBERS_SHOWN: usize = 30;

impl AnemoApp {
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
                // Requests to join or write come first, then the members, then
                // those banned, each under its own heading but the
                // members when nothing comes before them.
                let mut heading = None;
                for (ix, member) in all.iter().take(shown).enumerate() {
                    let group = heading_of(member.membership);
                    if heading != Some(group) {
                        if heading.is_some() || group != "Members" {
                            list = list.child(
                                div()
                                    .when(heading.is_some(), |d| d.pt_2())
                                    .t_meta()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(muted)
                                    .child(group),
                            );
                        }
                        heading = Some(group);
                    }
                    list = list.child(self.render_info_member(info, ix, member, cx));
                    if self.open.member.as_ref() == Some(&member.id) {
                        list =
                            list.child(div().pl(px(40.)).pb_2().child(self.render_member_actions(
                                member,
                                &self.own_id(cx),
                                info.room(),
                                ignored.contains(&member.id),
                                palette,
                                window,
                                cx,
                            )));
                    }
                }
                if all.len() > MEMBERS_SHOWN && !self.open.all_members {
                    list = list.child(
                        div().flex().ml(px(-8.)).pt_1().child(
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

    fn render_info_member(
        &self,
        info: &Info,
        ix: usize,
        member: &Member,
        cx: &Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let palette = info.palette;
        let muted = palette.muted_foreground;
        let can = info.protocol.capabilities();
        let room = info.room();
        let chat = self.chat.read(cx);
        let account = chat.active();
        let detail = member_detail(member);
        let role = member.role();
        let id = member.id.clone();
        div()
            .id(("info-member", ix))
            .flex()
            .items_center()
            .gap_2()
            .py_1()
            // The pictures on the section's edge, and
            // the hover fill past it.
            .mx(px(-8.))
            .px_2()
            .rounded(px(8.))
            // XMPP rooms have actions once joined.
            .when(can.members_before_joining || room.is_some(), |d| {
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
                account.and_then(|a| a.avatar_image(member.avatar.as_deref())),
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
                    .children(
                        detail.map(|detail| {
                            div().truncate().t_meta().text_color(muted).child(detail)
                        }),
                    ),
            )
            .children(role.map(|role| tag(role, palette.muted, palette.muted_foreground)))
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
    fn a_members_line_leaves_out_what_the_name_says() {
        let occupant = member("room@muc.example.org/Ana", "Ana", Membership::Joined);
        assert_eq!(member_detail(&occupant), None);
        let invited = member("@bo:example.org", "Bo", Membership::Invited);
        assert_eq!(
            member_detail(&invited).as_deref(),
            Some("@bo:example.org · Invited")
        );
    }
}
