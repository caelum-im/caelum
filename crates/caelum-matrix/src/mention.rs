// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Mentioning room members: finding them by name, and marking them in a
//! message so their clients notify them.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::error::SdkResult as _;
use crate::html::escape;
use anyhow::{Context as _, Result};
use caelum_core::{ConversationId, Member, Membership, RoomEvent, best_members};
use matrix_sdk::RoomMemberships;
use matrix_sdk::ruma::events::Mentions;
use matrix_sdk::ruma::events::room::message::{
    EmoteMessageEventContent, FormattedBody, MessageFormat, MessageType,
    RoomMessageEventContentWithoutRelation, TextMessageEventContent,
};
use matrix_sdk::ruma::{OwnedUserId, UserId};

use crate::Session;

impl Session {
    /// Answers `FindMembers` with the room's joined and invited members,
    /// other than the user, that best match `query`.
    pub(crate) async fn find_members(
        &self,
        conversation: ConversationId,
        query: String,
    ) -> Result<()> {
        let room = self.room(&conversation)?;
        let own = self.client.user_id();
        let members = room
            .members(RoomMemberships::JOIN | RoomMemberships::INVITE)
            .await
            .into_anyhow()
            .context("listing the room's members")?
            .into_iter()
            .filter(|m| Some(m.user_id()) != own)
            .map(|m| member(&m))
            .chain(call_everyone(&room).await.then(Member::everyone))
            .collect();
        self.ctx.events.send(RoomEvent::MemberMatches {
            conversation,
            members: best_members(members, &query),
            query,
        });
        Ok(())
    }

    /// Answers `ListMembers` with those asking to join, the room's joined
    /// and invited members, the user first, then by name, and then those
    /// banned.
    pub(crate) async fn list_members(&self, conversation: ConversationId) -> Result<()> {
        let room = self.room(&conversation)?;
        if let Some(open) = self.timelines.get(&conversation) {
            open.members_listed.store(true, Ordering::Relaxed);
        }
        send_members(&room, conversation, &self.ctx.events).await
    }
}

/// Whether the user may mention everyone in a room at once.
async fn call_everyone(room: &matrix_sdk::Room) -> bool {
    match room.power_levels().await {
        Ok(levels) => levels.user_can_trigger_room_notification(room.own_user_id()),
        Err(_) => false,
    }
}

/// Lists an open room's members again whenever sync changes them: someone
/// joins, leaves, is invited, asks to join or is banned, a power level
/// changes, or a member changes their name or picture. Until the UI asks
/// for the list (`listed`), only a change in who asks to join is sent,
/// which the room shows without the list.
pub(crate) fn follow_members(
    room: matrix_sdk::Room,
    conversation: ConversationId,
    events: caelum_core::EventSink,
    listed: Arc<AtomicBool>,
) -> caelum_core::rt::JoinHandle<()> {
    use tokio::sync::broadcast::error::{RecvError, TryRecvError};
    caelum_core::rt::spawn(async move {
        let mut updates = room.room_member_updates_sender.subscribe();
        let mut asking = knocking(&room).await;
        loop {
            if let Err(RecvError::Closed) = updates.recv().await {
                return;
            }
            // A sync brings changes to many members at once, as when
            // someone with many rooms changes their name.
            caelum_core::rt::time::sleep(MEMBER_UPDATES_SETTLE).await;
            while !matches!(
                updates.try_recv(),
                Err(TryRecvError::Empty | TryRecvError::Closed)
            ) {}
            let now_asking = knocking(&room).await;
            let changed = now_asking != asking;
            asking = now_asking;
            if (changed || listed.load(Ordering::Relaxed))
                && let Err(e) = send_members(&room, conversation.clone(), &events).await
            {
                log::warn!("listing members: {e:#}");
            }
        }
    })
}

/// How long member updates are gathered before the list is sent again.
const MEMBER_UPDATES_SETTLE: std::time::Duration = std::time::Duration::from_millis(300);

/// Who asks to join a room.
async fn knocking(room: &matrix_sdk::Room) -> Vec<OwnedUserId> {
    room.members_no_sync(RoomMemberships::KNOCK)
        .await
        .map(|members| members.iter().map(|m| m.user_id().to_owned()).collect())
        .unwrap_or_default()
}

/// A room member as the UI lists them.
fn member(m: &matrix_sdk::room::RoomMember) -> Member {
    use matrix_sdk::ruma::events::room::member::MembershipState;
    Member {
        id: m.user_id().to_string(),
        name: m.name().to_owned(),
        avatar: m.avatar_url().map(|url| url.to_string()),
        power: crate::manage::power(m.power_level()),
        membership: match m.membership() {
            MembershipState::Ban => Membership::Banned,
            MembershipState::Invite => Membership::Invited,
            MembershipState::Knock => Membership::Knocking,
            _ => Membership::Joined,
        },
        only_reads: false,
    }
}

/// Sends those asking to join, then the room's joined and invited members,
/// the user first, then by name, and then those banned.
pub(crate) async fn send_members(
    room: &matrix_sdk::Room,
    conversation: ConversationId,
    events: &caelum_core::EventSink,
) -> Result<()> {
    let own = room.own_user_id();
    let mut members: Vec<(u8, bool, String, Member)> = room
        .members(
            RoomMemberships::JOIN
                | RoomMemberships::INVITE
                | RoomMemberships::KNOCK
                | RoomMemberships::BAN,
        )
        .await
        .into_anyhow()
        .context("listing the room's members")?
        .into_iter()
        .map(|m| {
            let member = member(&m);
            (
                match member.membership {
                    Membership::Knocking => 0,
                    Membership::Banned => 2,
                    _ => 1,
                },
                m.user_id() != own,
                member.name.to_lowercase(),
                member,
            )
        })
        .collect();
    members.sort_by(|a, b| (a.0, a.1, &a.2).cmp(&(b.0, b.1, &b.2)));
    events.send(RoomEvent::Members {
        conversation,
        members: members.into_iter().map(|(_, _, _, m)| m).collect(),
    });
    Ok(())
}

/// A text message from the composer's Markdown. It always says whom it
/// mentions (`m.mentions`, possibly no one), which keeps other people's
/// clients from guessing mentions from names in the text. Each mentioned
/// name becomes a link to the member, which clients show as a pill. A
/// message starting with `/me ` goes as an action by the user (`m.emote`).
pub fn text_message(body: String, mentions: &[Member]) -> RoomMessageEventContentWithoutRelation {
    let (emote, body) = match emote_body(&body) {
        Some(action) => (true, action),
        None => (false, body),
    };
    let (text, mentioned) = caption(body, mentions);
    let message = match emote {
        true => {
            let mut emote = EmoteMessageEventContent::plain(text.body);
            emote.formatted = text.formatted;
            MessageType::Emote(emote)
        }
        false => MessageType::Text(text),
    };
    RoomMessageEventContentWithoutRelation::new(message).add_mentions(mentioned)
}

/// The text of a file's caption, or of a message, and whom it mentions: as
/// [`text_message`], without its command.
pub fn caption(body: String, mentions: &[Member]) -> (TextMessageEventContent, Mentions) {
    let mentioned: Vec<(OwnedUserId, &str)> = mentions
        .iter()
        .filter_map(|m| Some((UserId::parse(&m.id).ok()?, m.name.as_str())))
        .collect();
    let mut text = TextMessageEventContent::markdown(body);
    if !mentioned.is_empty() {
        let mut html = match text.formatted.take() {
            Some(formatted) if formatted.format == MessageFormat::Html => formatted.body,
            _ => escape(&text.body).replace('\n', "<br>"),
        };
        // Longer names first, so a name inside another one does not take
        // its place.
        let mut by_length = mentioned.clone();
        by_length.sort_by_key(|(_, name)| std::cmp::Reverse(name.len()));
        for (user, name) in by_length {
            html = link_name(&html, &escape(name), &format!("https://matrix.to/#/{user}"));
        }
        text.formatted = Some(FormattedBody::html(html));
    }
    text.formatted = hide_marked(&text.body, text.formatted.take());
    let mut all = Mentions::with_user_ids(mentioned.into_iter().map(|(user, _)| user));
    all.room = mentions.iter().any(Member::is_everyone);
    (text, all)
}

/// The message type for the composer's Markdown, without mentions: an
/// action (`m.emote`) for text starting with `/me `, else plain text. For
/// edits, which keep what the message was.
pub fn message_type(body: String) -> MessageType {
    let (emote, body) = match emote_body(&body) {
        Some(action) => (true, action),
        None => (false, body),
    };
    let mut text = TextMessageEventContent::markdown(body);
    text.formatted = hide_marked(&text.body, text.formatted.take());
    match emote {
        true => {
            let mut emote = EmoteMessageEventContent::plain(text.body);
            emote.formatted = text.formatted;
            MessageType::Emote(emote)
        }
        false => MessageType::Text(text),
    }
}

/// The formatting of `body` with what it marks `||like this||` hidden. The
/// plain text keeps the marks, which tell those who only see that.
pub(crate) fn hide_marked(body: &str, formatted: Option<FormattedBody>) -> Option<FormattedBody> {
    let html = match &formatted {
        Some(formatted) if formatted.format == MessageFormat::Html => formatted.body.clone(),
        _ => escape(body).replace('\n', "<br>"),
    };
    match crate::html::hide_marked(&html) {
        Some(hidden) => Some(FormattedBody::html(hidden)),
        None => formatted,
    }
}

/// What the user does in a `/me` message: the text after the command.
fn emote_body(body: &str) -> Option<String> {
    let action = body.strip_prefix("/me ")?.trim_start();
    (!action.is_empty()).then(|| action.to_owned())
}

/// Wraps the first `name` in `html` in a link to `href`: in text only, not
/// inside a tag or an existing link.
fn link_name(html: &str, name: &str, href: &str) -> String {
    if name.is_empty() {
        return html.to_owned();
    }
    let mut in_link = false;
    let mut at = 0;
    while at < html.len() {
        if html[at..].starts_with('<') {
            let end = html[at..].find('>').map_or(html.len(), |e| at + e + 1);
            let tag = html[at..end].to_ascii_lowercase();
            if tag.starts_with("<a ") || tag == "<a>" {
                in_link = true;
            } else if tag.starts_with("</a") {
                in_link = false;
            }
            at = end;
            continue;
        }
        let end = html[at..].find('<').map_or(html.len(), |e| at + e);
        if !in_link && let Some(found) = html[at..end].find(name) {
            let start = at + found;
            return format!(
                "{}<a href=\"{href}\">{name}</a>{}",
                &html[..start],
                &html[start + name.len()..]
            );
        }
        at = end;
    }
    html.to_owned()
}

#[cfg(test)]
mod tests {
    use matrix_sdk::ruma::events::room::message::MessageType;

    use super::*;

    fn member(id: &str, name: &str) -> Member {
        Member::new(id, name)
    }

    fn sent(body: &str, mentions: &[Member]) -> (TextMessageEventContent, Mentions) {
        let content = text_message(body.into(), mentions);
        let MessageType::Text(text) = content.msgtype else {
            panic!("a text message");
        };
        (text, content.mentions.expect("m.mentions"))
    }

    #[test]
    fn mentioned_names_become_links_and_mentions() {
        let ann = member("@ann:example.org", "Ann");
        let annabel = member("@annabel:example.org", "Annabel");
        let (text, mentions) = sent("Annabel and Ann, *look*", &[ann, annabel]);
        assert_eq!(text.body, "Annabel and Ann, *look*");
        assert_eq!(
            text.formatted.unwrap().body,
            "<a href=\"https://matrix.to/#/@annabel:example.org\">Annabel</a> and \
             <a href=\"https://matrix.to/#/@ann:example.org\">Ann</a>, <em>look</em>"
        );
        assert_eq!(mentions.user_ids.len(), 2);
    }

    #[test]
    fn plain_text_gets_a_formatted_body_only_with_mentions() {
        let (text, mentions) = sent("hi there", &[]);
        assert!(text.formatted.is_none());
        assert!(mentions.user_ids.is_empty());
        let (text, _) = sent("Bo &\nhi", &[member("@bo:example.org", "Bo &")]);
        assert_eq!(
            text.formatted.unwrap().body,
            "<a href=\"https://matrix.to/#/@bo:example.org\">Bo &amp;</a><br>hi"
        );
    }

    #[test]
    fn names_inside_tags_and_links_are_left_alone() {
        let html = "<a href=\"https://ann.example\">Ann</a> <span title=\"Ann\">Ann</span>";
        assert_eq!(
            link_name(html, "Ann", "u"),
            "<a href=\"https://ann.example\">Ann</a> <span title=\"Ann\"><a href=\"u\">Ann</a></span>"
        );
        assert_eq!(link_name("x", "Ann", "u"), "x");
    }

    #[test]
    fn addresses_that_are_not_user_ids_are_skipped() {
        let (text, mentions) = sent("hi Ann", &[member("room@muc/Ann", "Ann")]);
        assert!(text.formatted.is_none());
        assert!(mentions.user_ids.is_empty());
    }

    #[test]
    fn everyone_is_mentioned_by_the_room() {
        let (text, mentions) = sent("@room lunch", &[Member::everyone()]);
        assert!(mentions.room && mentions.user_ids.is_empty());
        assert!(text.formatted.is_none());
        let (_, mentions) = sent("@room lunch", &[]);
        assert!(!mentions.room);
    }

    #[test]
    fn marked_text_is_sent_as_a_spoiler() {
        let (text, _) = sent("so ||they win|| & go", &[]);
        assert_eq!(text.body, "so ||they win|| & go");
        assert_eq!(
            text.formatted.unwrap().body,
            "so <span data-mx-spoiler>they win</span> &amp; go"
        );
        let MessageType::Emote(emote) = message_type("/me ||*hides*||".into()) else {
            panic!("an emote");
        };
        assert_eq!(
            emote.formatted.unwrap().body,
            "<span data-mx-spoiler><em>hides</em></span>"
        );
    }

    #[test]
    fn slash_me_sends_an_emote() {
        let ann = member("@ann:example.org", "Ann");
        let content = text_message("/me waves at Ann".into(), &[ann]);
        let MessageType::Emote(emote) = content.msgtype else {
            panic!("an emote");
        };
        assert_eq!(emote.body, "waves at Ann");
        assert!(
            emote
                .formatted
                .unwrap()
                .body
                .contains("matrix.to/#/@ann:example.org")
        );
        assert!(
            matches!(message_type("/me nods".into()), MessageType::Emote(e) if e.body == "nods")
        );
        // Without an action, or without the space, it is text.
        assert!(matches!(message_type("/me ".into()), MessageType::Text(_)));
        assert!(matches!(message_type("/meow".into()), MessageType::Text(_)));
    }
}
