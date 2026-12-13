//! Mentioning room members: finding them by name, and marking them in a
//! message so their clients notify them.

use anyhow::{Context as _, Result};
use conflux_core::{BackendEvent, ConversationId, Member, best_members};
use matrix_sdk::RoomMemberships;
use matrix_sdk::ruma::events::Mentions;
use matrix_sdk::ruma::events::room::message::{
    FormattedBody, MessageFormat, MessageType, RoomMessageEventContentWithoutRelation,
    TextMessageEventContent,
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
            .context("listing the room's members")?
            .into_iter()
            .filter(|m| Some(m.user_id()) != own)
            .map(|m| Member {
                id: m.user_id().to_string(),
                name: m.name().to_owned(),
            })
            .collect();
        self.ctx.events.send(BackendEvent::MemberMatches {
            conversation,
            members: best_members(members, &query),
            query,
        });
        Ok(())
    }

    /// Answers `ListMembers` with the room's joined and invited members,
    /// the user first, then by name.
    pub(crate) async fn list_members(&self, conversation: ConversationId) -> Result<()> {
        let room = self.room(&conversation)?;
        let own = self.client.user_id();
        let mut members: Vec<(bool, String, Member)> = room
            .members(RoomMemberships::JOIN | RoomMemberships::INVITE)
            .await
            .context("listing the room's members")?
            .into_iter()
            .map(|m| {
                let member = Member {
                    id: m.user_id().to_string(),
                    name: m.name().to_owned(),
                };
                (Some(m.user_id()) != own, member.name.to_lowercase(), member)
            })
            .collect();
        members.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
        self.ctx.events.send(BackendEvent::Members {
            conversation,
            members: members.into_iter().map(|(_, _, m)| m).collect(),
        });
        Ok(())
    }
}

/// A text message from the composer's Markdown. It always says whom it
/// mentions (`m.mentions`, possibly no one), which keeps other people's
/// clients from guessing mentions from names in the text. Each mentioned
/// name becomes a link to the member, which clients show as a pill.
pub fn text_message(body: String, mentions: &[Member]) -> RoomMessageEventContentWithoutRelation {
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
    let users = mentioned.into_iter().map(|(user, _)| user);
    RoomMessageEventContentWithoutRelation::new(MessageType::Text(text))
        .add_mentions(Mentions::with_user_ids(users))
}

/// Escapes text for HTML as the Markdown renderer does.
fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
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
        Member {
            id: id.into(),
            name: name.into(),
        }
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
}
