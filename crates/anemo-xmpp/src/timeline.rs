//! The messages of each conversation seen this session, so that later
//! stanzas can change them: corrections (XEP-0308), retractions (XEP-0424)
//! and reactions (XEP-0444), and so replies (XEP-0461) can quote them.
//!
//! XMPP refers to a message by its stanza `id` in one-to-one chats and by
//! the room-assigned stanza id in group chats, while the UI knows each
//! message by one stable id. This module keeps every id a message is known
//! by. An action may arrive before its message, as when history is paged
//! backwards, so actions on unknown messages wait until the message shows
//! up.

use std::collections::HashMap;

use anemo_core::markup::Rich;
use anemo_core::{Message, MessageKind, MessageState, Reaction, ReplyPreview};
use tokio_xmpp::jid::BareJid;

use crate::index::Known;
use crate::parse::{Action, Parsed, ReplyRef};
use crate::sharing::Remote;

#[derive(Default)]
pub struct Timelines {
    conversations: HashMap<BareJid, Conversation>,
}

#[derive(Default)]
struct Conversation {
    /// By the id the UI knows.
    records: HashMap<String, Record>,
    /// Every id a message is known by, to the id the UI knows.
    ids: HashMap<String, String>,
    /// Actions on messages not seen yet, by the id they refer to.
    waiting: HashMap<String, Vec<Waiting>>,
    /// Replies whose original is not seen yet, by the id they refer to.
    unresolved_replies: HashMap<String, Vec<String>>,
}

struct Record {
    message: Message,
    stanza_id: Option<String>,
    room_id: Option<String>,
    /// The id the conversation's archive knows it by (XEP-0359).
    archive_id: Option<String>,
    /// The sender's id in the room (XEP-0421), where the room sets it.
    occupant_id: Option<String>,
    reply: Option<ReplyRef>,
    /// Where the attachment can be downloaded.
    media: Option<Remote>,
    /// When the correction now shown was sent.
    corrected_at: i64,
    /// Each sender's reactions and when they set them, in the order the
    /// senders first reacted.
    reactions: Vec<(String, Vec<String>, i64)>,
}

struct Waiting {
    sender: String,
    occupant_id: Option<String>,
    at: i64,
    action: Action,
    body: String,
    formatted: Option<Rich>,
}

impl Timelines {
    /// Applies a parsed message to its conversation and returns the
    /// messages to show again. `own_sender` is our sender id there.
    pub fn apply(&mut self, parsed: Parsed, own_sender: &str) -> Vec<Message> {
        let conversation = self
            .conversations
            .entry(parsed.conversation.clone())
            .or_default();
        let sender = parsed.message.sender_id.clone();
        let at = parsed.message.timestamp_ms;
        match parsed.action {
            Action::New => conversation.add(parsed, own_sender),
            action => {
                let target = match &action {
                    Action::Correction { target }
                    | Action::Retraction { target }
                    | Action::Moderation { target }
                    | Action::Reactions { target, .. } => target.clone(),
                    Action::New => unreachable!(),
                };
                let waiting = Waiting {
                    sender,
                    occupant_id: parsed.occupant_id,
                    at,
                    action,
                    body: parsed.message.body,
                    formatted: parsed.message.formatted,
                };
                match conversation.ids.get(&target).cloned() {
                    Some(id) => {
                        if conversation.act(&id, waiting) {
                            conversation.render_with_replies(&id, own_sender)
                        } else {
                            Vec::new()
                        }
                    }
                    None => {
                        conversation
                            .waiting
                            .entry(target)
                            .or_default()
                            .push(waiting);
                        Vec::new()
                    }
                }
            }
        }
    }

    /// Gives the messages of `conversation` that `sent_by` picks the
    /// picture `avatar`. Returns those that changed, to show again.
    pub fn set_sender_avatar(
        &mut self,
        conversation: &BareJid,
        sent_by: impl Fn(&Message) -> bool,
        avatar: Option<&str>,
        own_sender: &str,
    ) -> Vec<Message> {
        let Some(conversation) = self.conversations.get_mut(conversation) else {
            return Vec::new();
        };
        let changed: Vec<String> = conversation
            .records
            .iter_mut()
            .filter(|(_, r)| sent_by(&r.message) && r.message.sender_avatar.as_deref() != avatar)
            .map(|(id, r)| {
                r.message.sender_avatar = avatar.map(str::to_owned);
                id.clone()
            })
            .collect();
        changed
            .iter()
            .map(|id| conversation.render(id, own_sender))
            .collect()
    }

    /// The conversations with messages this session.
    pub fn conversations(&self) -> impl Iterator<Item = &BareJid> {
        self.conversations.keys()
    }

    /// Sets the state of an own message. Returns it to show again.
    pub fn set_state(
        &mut self,
        conversation: &BareJid,
        id: &str,
        state: MessageState,
        own_sender: &str,
    ) -> Option<Message> {
        let conversation = self.conversations.get_mut(conversation)?;
        conversation.records.get_mut(id)?.message.state = state;
        Some(conversation.render(id, own_sender))
    }

    /// Where a message's attachment can be downloaded.
    pub fn media(&self, conversation: &BareJid, id: &str) -> Option<Remote> {
        self.record(conversation, id)?.media.clone()
    }

    /// Records where an own upload can be downloaded once it is sent.
    pub fn set_media(&mut self, conversation: &BareJid, id: &str, media: Remote) {
        if let Some(record) = self
            .conversations
            .get_mut(conversation)
            .and_then(|c| c.records.get_mut(id))
            && record.message.kind != MessageKind::Redacted
        {
            record.media = Some(media);
        }
    }

    /// The messages of `conversation` seen this session that hold every
    /// word of `query`, newest first.
    pub fn search(&self, conversation: &BareJid, query: &str) -> Vec<Message> {
        let mut found: Vec<Message> = self
            .conversations
            .get(conversation)
            .map(|c| {
                c.records
                    .values()
                    .map(|r| &r.message)
                    .filter(|m| {
                        matches!(
                            m.kind,
                            MessageKind::Text | MessageKind::Emote | MessageKind::Notice
                        ) && anemo_core::matches_query(&m.body, query)
                    })
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        found.sort_by_key(|m| std::cmp::Reverse(m.timestamp_ms));
        found
    }

    pub fn get(&self, conversation: &BareJid, id: &str) -> Option<&Message> {
        Some(&self.record(conversation, id)?.message)
    }

    /// The id other clients know a message by: the room's stanza id in
    /// group chats, the stanza `id` otherwise. `None` while a group chat
    /// message waits for the room to assign one.
    pub fn reference(&self, conversation: &BareJid, id: &str, group: bool) -> Option<String> {
        let record = self.record(conversation, id)?;
        if group {
            record.room_id.clone()
        } else {
            record.stanza_id.clone().or_else(|| Some(id.to_owned()))
        }
    }

    /// The id corrections refer to: always the stanza `id` (XEP-0308).
    pub fn correction_reference(&self, conversation: &BareJid, id: &str) -> Option<String> {
        let record = self.record(conversation, id)?;
        record.stanza_id.clone().or_else(|| Some(id.to_owned()))
    }

    /// How a message is known beside the id it shows under.
    pub fn known(&self, conversation: &BareJid, id: &str) -> Known {
        self.record(conversation, id)
            .map(|r| Known {
                ids: [&r.stanza_id, &r.archive_id, &r.room_id]
                    .into_iter()
                    .flatten()
                    .cloned()
                    .collect(),
                occupant: r.occupant_id.clone(),
            })
            .unwrap_or_default()
    }

    /// The reactions `sender` has on a message.
    pub fn reactions_of(&self, conversation: &BareJid, id: &str, sender: &str) -> Vec<String> {
        self.record(conversation, id)
            .and_then(|r| r.reactions.iter().find(|(s, _, _)| s == sender))
            .map(|(_, keys, _)| keys.clone())
            .unwrap_or_default()
    }

    /// The archive id of the latest message in a conversation that has
    /// one: what a displayed marker for all of it names (XEP-0490).
    pub fn latest_archive_id(&self, conversation: &BareJid) -> Option<String> {
        self.conversations
            .get(conversation)?
            .records
            .values()
            .filter(|r| r.archive_id.is_some() && r.message.kind != MessageKind::Redacted)
            .max_by_key(|r| r.message.timestamp_ms)
            .and_then(|r| r.archive_id.clone())
    }

    /// How many messages from others came after the one the archive knows
    /// as `archive_id`; `None` when that message is not known here.
    pub fn unread_after(&self, conversation: &BareJid, archive_id: &str) -> Option<u64> {
        let conversation = self.conversations.get(conversation)?;
        let read = conversation
            .records
            .get(conversation.ids.get(archive_id)?)?
            .message
            .timestamp_ms;
        let unread = conversation
            .records
            .values()
            .filter(|r| !r.message.own && r.message.timestamp_ms > read)
            .count();
        Some(unread as u64)
    }

    fn record(&self, conversation: &BareJid, id: &str) -> Option<&Record> {
        let conversation = self.conversations.get(conversation)?;
        let id = conversation.ids.get(id)?;
        conversation.records.get(id)
    }
}

impl Conversation {
    fn add(&mut self, parsed: Parsed, own_sender: &str) -> Vec<Message> {
        let ids: Vec<String> = [
            Some(parsed.message.id.clone()),
            parsed.stanza_id.clone(),
            parsed.room_id.clone(),
            parsed.archive_id.clone(),
        ]
        .into_iter()
        .flatten()
        .collect();
        // Another copy of a known message (reflection, carbon, archive):
        // learn its ids and state, but keep corrections and reactions.
        let known = ids.iter().find_map(|i| {
            let id = self.ids.get(i)?;
            let record = self.records.get(id)?;
            (record.message.sender_id == parsed.message.sender_id).then(|| id.clone())
        });
        if let Some(id) = known {
            let record = self.records.get_mut(&id).expect("indexed record");
            record.stanza_id = record.stanza_id.take().or(parsed.stanza_id);
            record.room_id = record.room_id.take().or(parsed.room_id);
            record.archive_id = record.archive_id.take().or(parsed.archive_id);
            record.occupant_id = record.occupant_id.take().or(parsed.occupant_id);
            if record.message.kind != MessageKind::Redacted {
                record.media = record.media.take().or(parsed.media);
            }
            if matches!(
                record.message.state,
                MessageState::Sending | MessageState::Failed
            ) {
                record.message.state = parsed.message.state;
            }
            for i in &ids {
                self.ids.entry(i.clone()).or_insert_with(|| id.clone());
            }
            return self.resolve(&ids, &id, own_sender);
        }

        let id = parsed.message.id.clone();
        if self.records.contains_key(&id) {
            // The same id from another sender: not a copy, and not ours to
            // replace.
            return Vec::new();
        }
        if let Some(reply) = &parsed.reply {
            self.unresolved_replies
                .entry(reply.id.clone())
                .or_default()
                .push(id.clone());
        }
        self.records.insert(
            id.clone(),
            Record {
                message: parsed.message,
                stanza_id: parsed.stanza_id,
                room_id: parsed.room_id,
                archive_id: parsed.archive_id,
                occupant_id: parsed.occupant_id,
                reply: parsed.reply,
                media: parsed.media,
                corrected_at: i64::MIN,
                reactions: Vec::new(),
            },
        );
        for i in &ids {
            self.ids.entry(i.clone()).or_insert_with(|| id.clone());
        }
        self.resolve(&ids, &id, own_sender)
    }

    /// Applies the actions and replies that waited for message `id`, known
    /// by `ids`, and returns everything to show again.
    fn resolve(&mut self, ids: &[String], id: &str, own_sender: &str) -> Vec<Message> {
        let mut waiting: Vec<Waiting> = ids
            .iter()
            .filter_map(|i| self.waiting.remove(i))
            .flatten()
            .collect();
        waiting.sort_by_key(|w| w.at);
        for action in waiting {
            self.act(id, action);
        }
        let mut out = vec![self.render(id, own_sender)];
        let replies: Vec<String> = ids
            .iter()
            .filter_map(|i| self.unresolved_replies.remove(i))
            .flatten()
            .collect();
        out.extend(replies.iter().map(|reply| self.render(reply, own_sender)));
        out
    }

    /// Applies an action to message `id`. Returns whether it changed.
    fn act(&mut self, id: &str, action: Waiting) -> bool {
        let Some(record) = self.records.get_mut(id) else {
            return false;
        };
        // The same person: by their id in the room where it sets one, as
        // a nickname may change hands (XEP-0421), else by their address.
        let by_sender = match (&record.occupant_id, &action.occupant_id) {
            (Some(theirs), Some(sender)) => theirs == sender,
            _ => record.message.sender_id == action.sender,
        };
        let retracted = record.message.kind == MessageKind::Redacted;
        match action.action {
            Action::Correction { .. } => {
                if !by_sender || retracted || action.at < record.corrected_at {
                    return false;
                }
                record.corrected_at = action.at;
                (record.message.kind, record.message.body) = crate::parse::text_kind(action.body);
                record.message.formatted = action.formatted;
                record.message.edited = true;
            }
            Action::Retraction { .. } => {
                if !by_sender || retracted {
                    return false;
                }
                record.message.kind = MessageKind::Redacted;
                record.message.body = "Message deleted".to_owned();
                record.message.formatted = None;
                record.message.edited = false;
                record.message.attachment = None;
                record.media = None;
                record.reply = None;
                record.reactions.clear();
            }
            Action::Moderation { .. } => {
                // The room speaks for itself only.
                let room = record
                    .message
                    .sender_id
                    .split_once('/')
                    .map(|(room, _)| room);
                if retracted || room != Some(action.sender.as_str()) {
                    return false;
                }
                record.message.kind = MessageKind::Redacted;
                record.message.body = match action.body.trim() {
                    "" => "Removed by a moderator".to_owned(),
                    reason => format!("Removed by a moderator: {reason}"),
                };
                record.message.formatted = None;
                record.message.edited = false;
                record.message.attachment = None;
                record.media = None;
                record.reply = None;
                record.reactions.clear();
            }
            Action::Reactions { keys, .. } => {
                if retracted {
                    return false;
                }
                match record
                    .reactions
                    .iter_mut()
                    .find(|(s, _, _)| *s == action.sender)
                {
                    Some(entry) if entry.2 > action.at => return false,
                    Some(entry) => {
                        entry.1 = keys;
                        entry.2 = action.at;
                    }
                    None => record.reactions.push((action.sender, keys, action.at)),
                }
                record.reactions.retain(|(_, keys, _)| !keys.is_empty());
            }
            Action::New => return false,
        }
        true
    }

    /// Message `id` and the replies that quote it.
    fn render_with_replies(&self, id: &str, own_sender: &str) -> Vec<Message> {
        let mut out = vec![self.render(id, own_sender)];
        out.extend(
            self.records
                .iter()
                .filter(|(_, r)| {
                    r.reply.as_ref().is_some_and(|reply| {
                        self.ids.get(&reply.id).map(String::as_str) == Some(id)
                    })
                })
                .map(|(reply, _)| self.render(reply, own_sender)),
        );
        out
    }

    /// The message as the UI shows it.
    fn render(&self, id: &str, own_sender: &str) -> Message {
        let record = &self.records[id];
        let mut message = record.message.clone();
        message.reactions = Vec::new();
        for (sender, keys, _) in &record.reactions {
            for key in keys {
                match message.reactions.iter_mut().find(|r| &r.key == key) {
                    Some(reaction) => {
                        reaction.count += 1;
                        reaction.own |= sender == own_sender;
                    }
                    None => message.reactions.push(Reaction {
                        key: key.clone(),
                        count: 1,
                        own: sender == own_sender,
                    }),
                }
            }
        }
        message.reply_to = record.reply.as_ref().map(|reply| {
            let original = self.ids.get(&reply.id).and_then(|id| self.records.get(id));
            match (original, &reply.quote) {
                (Some(original), _) => ReplyPreview {
                    sender_name: original.message.sender_name.clone(),
                    body: original.message.preview(),
                },
                (None, Some(quote)) => ReplyPreview {
                    sender_name: String::new(),
                    body: quote.clone(),
                },
                (None, None) => ReplyPreview {
                    sender_name: String::new(),
                    body: "The original message is not loaded".to_owned(),
                },
            }
        });
        message
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn room() -> BareJid {
        BareJid::new("friend@example.org").unwrap()
    }

    fn parsed(id: &str, sender: &str, body: &str, at: i64, action: Action) -> Parsed {
        let mut message = Message::text(id, sender, body, at);
        message.own = sender == "me@example.org";
        Parsed {
            stanza_id: Some(id.to_owned()),
            ..Parsed::own(room(), false, message, action)
        }
    }

    const ME: &str = "me@example.org";
    const FRIEND: &str = "friend@example.org";

    #[test]
    fn correction_from_the_sender_replaces_the_body() {
        let mut t = Timelines::default();
        t.apply(parsed("m1", FRIEND, "helo", 1, Action::New), ME);
        let out = t.apply(
            parsed(
                "m2",
                FRIEND,
                "hello",
                2,
                Action::Correction {
                    target: "m1".into(),
                },
            ),
            ME,
        );
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].id, "m1");
        assert_eq!(out[0].body, "hello");
        assert!(out[0].edited);
        // Someone else cannot correct it.
        let out = t.apply(
            parsed(
                "m3",
                ME,
                "pwned",
                3,
                Action::Correction {
                    target: "m1".into(),
                },
            ),
            ME,
        );
        assert!(out.is_empty());
        assert_eq!(t.get(&room(), "m1").unwrap().body, "hello");
    }

    #[test]
    fn actions_wait_for_their_message() {
        let mut t = Timelines::default();
        // Paging backwards: the newer actions arrive first.
        t.apply(
            parsed(
                "r1",
                ME,
                "",
                3,
                Action::Reactions {
                    target: "m1".into(),
                    keys: vec!["👍".into()],
                },
            ),
            ME,
        );
        t.apply(
            parsed(
                "c1",
                FRIEND,
                "fixed",
                2,
                Action::Correction {
                    target: "m1".into(),
                },
            ),
            ME,
        );
        let out = t.apply(parsed("m1", FRIEND, "fxed", 1, Action::New), ME);
        assert_eq!(out[0].body, "fixed");
        assert_eq!(
            out[0].reactions,
            vec![Reaction {
                key: "👍".into(),
                count: 1,
                own: true
            }]
        );
    }

    #[test]
    fn reactions_replace_the_senders_previous_set() {
        let mut t = Timelines::default();
        t.apply(parsed("m1", FRIEND, "hi", 1, Action::New), ME);
        let react = |keys: &[&str], sender: &str, at| {
            parsed(
                "x",
                sender,
                "",
                at,
                Action::Reactions {
                    target: "m1".into(),
                    keys: keys.iter().map(|k| k.to_string()).collect(),
                },
            )
        };
        t.apply(react(&["👍", "🎉"], FRIEND, 2), ME);
        let out = t.apply(react(&["👍"], ME, 3), ME);
        assert_eq!(out[0].reactions.len(), 2);
        assert_eq!(out[0].reactions[0].count, 2);
        assert!(out[0].reactions[0].own);
        let out = t.apply(react(&[], FRIEND, 4), ME);
        assert_eq!(out[0].reactions.len(), 1);
        assert_eq!(t.reactions_of(&room(), "m1", ME), vec!["👍".to_owned()]);
    }

    #[test]
    fn retraction_deletes_and_copies_keep_changes() {
        let mut t = Timelines::default();
        t.apply(parsed("m1", FRIEND, "oops", 1, Action::New), ME);
        t.apply(
            parsed(
                "m2",
                FRIEND,
                "",
                2,
                Action::Retraction {
                    target: "m1".into(),
                },
            ),
            ME,
        );
        // The archive copy arrives later and must not bring the text back.
        let out = t.apply(parsed("m1", FRIEND, "oops", 1, Action::New), ME);
        assert_eq!(out[0].kind, MessageKind::Redacted);
        assert_eq!(out[0].body, "Message deleted");
    }

    #[test]
    fn replies_quote_the_original_once_it_arrives() {
        let mut t = Timelines::default();
        let mut reply = parsed("m2", ME, "sure", 2, Action::New);
        reply.reply = Some(ReplyRef {
            id: "m1".into(),
            quote: Some("lunch?".into()),
        });
        let out = t.apply(reply, ME);
        assert_eq!(out[0].reply_to.as_ref().unwrap().body, "lunch?");
        let mut original = parsed("m1", FRIEND, "lunch at noon?", 1, Action::New);
        original.message.sender_name = "Friend".into();
        let out = t.apply(original, ME);
        assert_eq!(out.len(), 2);
        let preview = out[1].reply_to.clone().unwrap();
        assert_eq!(
            (preview.sender_name.as_str(), preview.body.as_str()),
            ("Friend", "lunch at noon?")
        );
    }

    #[test]
    fn group_references_use_the_room_id() {
        let mut t = Timelines::default();
        let mut echo = parsed("o1", "room@muc/me", "hi", 1, Action::New);
        echo.group = true;
        echo.message.state = MessageState::Sending;
        t.apply(echo.clone(), "room@muc/me");
        assert_eq!(t.reference(&room(), "o1", true), None);
        // The room reflects it with its own stanza id.
        let mut reflected = echo;
        reflected.message.state = MessageState::Sent;
        reflected.room_id = Some("sid-9".into());
        let out = t.apply(reflected, "room@muc/me");
        assert_eq!(out[0].state, MessageState::Sent);
        assert_eq!(t.reference(&room(), "o1", true).as_deref(), Some("sid-9"));
        assert_eq!(t.correction_reference(&room(), "o1").as_deref(), Some("o1"));
    }

    #[test]
    fn retracting_attachment_removes_media() {
        let mut t = Timelines::default();
        let mut photo = parsed("m1", FRIEND, "", 1, Action::New);
        photo.message.attachment = Some(anemo_core::Attachment {
            kind: anemo_core::AttachmentKind::Image,
            name: "test.jpg".into(),
            ..Default::default()
        });
        photo.media = Some(Remote::link("https://example.org/test.jpg"));
        t.apply(photo, ME);
        let out = t.apply(
            parsed(
                "m2",
                FRIEND,
                "",
                2,
                Action::Retraction {
                    target: "m1".into(),
                },
            ),
            ME,
        );
        assert_eq!(out[0].kind, MessageKind::Redacted);
        assert_eq!(out[0].attachment, None);
        assert_eq!(t.media(&room(), "m1"), None);
        t.set_media(&room(), "m1", Remote::link("https://example.org/late.jpg"));
        assert_eq!(t.media(&room(), "m1"), None);
    }

    #[test]
    fn rooms_moderate_and_occupant_ids_name_senders() {
        const ROOM: &str = "room@muc.example.org";
        let group = |id: &str, sender: &str, occupant: Option<&str>, action: Action| {
            let mut p = parsed(id, sender, "", 1, action);
            p.conversation = BareJid::new(ROOM).unwrap();
            p.group = true;
            p.room_id = Some(format!("sid-{id}"));
            p.occupant_id = occupant.map(str::to_owned);
            p
        };
        let me = "room@muc.example.org/me";
        let mut t = Timelines::default();
        let mut message = group(
            "a1",
            "room@muc.example.org/alice",
            Some("occ-a"),
            Action::New,
        );
        message.message.body = "hi".into();
        t.apply(message, me);
        // Someone who took Alice's nickname is not Alice.
        let out = t.apply(
            group(
                "x1",
                "room@muc.example.org/alice",
                Some("occ-m"),
                Action::Retraction {
                    target: "sid-a1".into(),
                },
            ),
            me,
        );
        assert!(out.is_empty());
        // Alice under another nickname is.
        let mut correction = group(
            "c1",
            "room@muc.example.org/alice2",
            Some("occ-a"),
            Action::Correction {
                target: "a1".into(),
            },
        );
        correction.message.body = "hello".into();
        correction.message.timestamp_ms = 2;
        assert_eq!(t.apply(correction, me)[0].body, "hello");
        // Only the room moderates.
        let mut fake = group(
            "f1",
            "elsewhere@muc.example.org",
            None,
            Action::Moderation {
                target: "sid-a1".into(),
            },
        );
        fake.message.body = "no".into();
        assert!(t.apply(fake, me).is_empty());
        let mut moderation = group(
            "m1",
            ROOM,
            None,
            Action::Moderation {
                target: "sid-a1".into(),
            },
        );
        moderation.message.body = "Spam".into();
        let out = t.apply(moderation, me);
        assert_eq!(out[0].kind, MessageKind::Redacted);
        assert_eq!(out[0].body, "Removed by a moderator: Spam");
    }
}
