// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Messages as they are kept for the next run (see `crate::messages`), and
//! taking up those an earlier run kept. The UI only gets the latest of them
//! at first, and the others as the user scrolls back.

use caelum_core::markup::Rich;
use caelum_core::{Attachment, CallCourse, Message, MessageKind, MessageState};
use serde::{Deserialize, Serialize};
use tokio_xmpp::jid::BareJid;

use super::{Author, Link, Reacted, Record, Timelines};
use crate::parse::ReplyRef;
use crate::sharing::{Described, Remote};
use crate::stickers::PackRef;

/// A message with all that is known of it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SavedRecord {
    pub id: String,
    sender: String,
    name: String,
    body: String,
    pub at: i64,
    pub order: u64,
    own: bool,
    state: MessageState,
    kind: MessageKind,
    #[serde(default)]
    encrypted: bool,
    #[serde(default)]
    edited: bool,
    #[serde(default)]
    formatted: Option<Rich>,
    #[serde(default)]
    attachment: Option<Attachment>,
    #[serde(default)]
    more_files: Vec<Attachment>,
    #[serde(default)]
    avatar: Option<String>,
    #[serde(default)]
    stanza_id: Option<String>,
    #[serde(default)]
    room_id: Option<String>,
    #[serde(default)]
    archive_id: Option<String>,
    #[serde(default)]
    occupant_id: Option<String>,
    #[serde(default)]
    reply: Option<ReplyRef>,
    #[serde(default)]
    answers: Option<String>,
    #[serde(default)]
    thread: Option<String>,
    #[serde(default)]
    media: Option<Remote>,
    #[serde(default)]
    file: Option<Described>,
    #[serde(default)]
    more: Vec<(Option<Remote>, Described)>,
    #[serde(default)]
    pack: Option<PackRef>,
    #[serde(default)]
    links: Vec<SavedLink>,
    /// When the correction now shown was sent, if one was.
    #[serde(default)]
    corrected_at: Option<i64>,
    #[serde(default)]
    reactions: Vec<SavedReaction>,
    #[serde(default)]
    call: CallCourse,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct SavedLink {
    stanza_id: Option<String>,
    archive_id: Option<String>,
    at: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct SavedReaction {
    sender: String,
    occupant_id: Option<String>,
    own: bool,
    keys: Vec<String>,
    at: i64,
}

impl SavedRecord {
    /// `None` for a message that could not be decrypted: when it comes again,
    /// it may be.
    pub(super) fn of(record: &Record) -> Option<Self> {
        let message = &record.message;
        if message.kind == MessageKind::Undecryptable {
            return None;
        }
        Some(Self {
            id: message.id.clone(),
            sender: message.sender_id.clone(),
            name: message.sender_name.clone(),
            body: message.body.clone(),
            at: message.timestamp_ms,
            order: record.order,
            own: message.own,
            state: message.state,
            kind: message.kind,
            encrypted: message.encrypted,
            edited: message.edited,
            formatted: message.formatted.clone(),
            attachment: message.attachment.clone(),
            more_files: message.more_files.clone(),
            avatar: message.sender_avatar.clone(),
            stanza_id: record.stanza_id.clone(),
            room_id: record.room_id.clone(),
            archive_id: record.archive_id.clone(),
            occupant_id: record.occupant_id.clone(),
            reply: record.reply.clone(),
            answers: record.answers.clone(),
            thread: record.thread.clone(),
            media: record.media.clone(),
            file: record.file.clone(),
            more: record.more.clone(),
            pack: record.pack.clone(),
            links: record
                .links
                .iter()
                .map(|link| SavedLink {
                    stanza_id: link.stanza_id.clone(),
                    archive_id: link.archive_id.clone(),
                    at: link.at,
                })
                .collect(),
            corrected_at: Some(record.corrected_at).filter(|at| *at != i64::MIN),
            reactions: record
                .reactions
                .iter()
                .map(|r| SavedReaction {
                    sender: r.author.sender.clone(),
                    occupant_id: r.author.occupant_id.clone(),
                    own: r.own,
                    keys: r.keys.clone(),
                    at: r.at,
                })
                .collect(),
            call: record.call,
        })
    }

    fn into_record(self) -> Record {
        let mut message = Message::text(self.id, self.sender, self.body, self.at);
        message.sender_name = self.name;
        message.own = self.own;
        message.state = match self.state {
            // The run that was sending it is over. If it did go out, its
            // copy from the archive says so.
            MessageState::Sending => MessageState::Failed,
            state => state,
        };
        message.kind = self.kind;
        message.encrypted = self.encrypted;
        message.edited = self.edited;
        message.formatted = self.formatted;
        message.attachment = self.attachment;
        message.more_files = self.more_files;
        message.sender_avatar = self.avatar;
        Record {
            message,
            stanza_id: self.stanza_id,
            room_id: self.room_id,
            archive_id: self.archive_id,
            occupant_id: self.occupant_id,
            reply: self.reply,
            answers: self.answers,
            thread: self.thread,
            media: self.media,
            file: self.file,
            more: self.more,
            pack: self.pack,
            links: self
                .links
                .into_iter()
                .map(|link| Link {
                    stanza_id: link.stanza_id,
                    archive_id: link.archive_id,
                    at: link.at,
                })
                .collect(),
            corrected_at: self.corrected_at.unwrap_or(i64::MIN),
            reactions: self
                .reactions
                .into_iter()
                .map(|r| Reacted {
                    author: Author {
                        sender: r.sender,
                        occupant_id: r.occupant_id,
                    },
                    own: r.own,
                    keys: r.keys,
                    at: r.at,
                })
                .collect(),
            call: self.call,
            order: self.order,
            kept: true,
            hidden: true,
        }
    }
}

impl Timelines {
    /// Takes up the messages an earlier run kept, before any of this one.
    /// The UI does not have them yet: see [`Self::reveal`].
    pub fn restore(&mut self, conversation: &BareJid, group: bool, mut saved: Vec<SavedRecord>) {
        if saved.is_empty() {
            return;
        }
        saved.sort_by_key(|r| (r.at, r.order));
        let conversation = self.conversations.entry(conversation.clone()).or_default();
        conversation.group = group;
        for saved in saved {
            let record = saved.into_record();
            let id = record.message.id.clone();
            if conversation.records.contains_key(&id) {
                continue;
            }
            conversation.order = conversation.order.max(record.order);
            let links = record
                .links
                .iter()
                .flat_map(|link| [&link.stanza_id, &link.archive_id]);
            let ids = [&record.stanza_id, &record.room_id, &record.archive_id]
                .into_iter()
                .chain(links)
                .flatten()
                .chain([&id]);
            for known in ids {
                conversation
                    .ids
                    .entry(known.clone())
                    .or_insert_with(|| id.clone());
            }
            let (thread, at) = (record.thread.clone(), record.message.timestamp_ms);
            let answers = record.reply.as_ref().map(|reply| reply.id.clone());
            conversation.records.insert(id.clone(), record);
            if let Some(thread) = thread {
                conversation.join_thread(&id, &thread, at);
            }
            // Its original comes first, or is not kept.
            if let Some(answers) = answers.filter(|a| !conversation.ids.contains_key(a)) {
                conversation
                    .unresolved_replies
                    .entry(answers)
                    .or_default()
                    .push(id);
            }
        }
    }

    /// Whether the UI does not have message `id` yet: it is not to show for
    /// a change to it, far above the others.
    pub fn is_hidden(&self, conversation: &BareJid, id: &str) -> bool {
        self.record(conversation, id).is_some_and(|r| r.hidden)
    }

    pub fn has_hidden(&self, conversation: &BareJid) -> bool {
        self.conversations
            .get(conversation)
            .is_some_and(|c| c.records.values().any(|r| r.hidden))
    }

    /// The latest `count` messages the UI does not have, oldest first, for it
    /// to show.
    pub fn reveal(&mut self, conversation: &BareJid, count: usize) -> Vec<Message> {
        self.reveal_where(conversation, count, |_| true)
    }

    /// The messages since `at` that the UI does not have.
    pub fn reveal_since(&mut self, conversation: &BareJid, at: i64) -> Vec<Message> {
        self.reveal_where(conversation, usize::MAX, |r| r.message.timestamp_ms >= at)
    }

    fn reveal_where(
        &mut self,
        conversation: &BareJid,
        count: usize,
        which: impl Fn(&Record) -> bool,
    ) -> Vec<Message> {
        let Some(conversation) = self.conversations.get_mut(conversation) else {
            return Vec::new();
        };
        let mut hidden: Vec<((i64, u64), String)> = conversation
            .records
            .iter()
            .filter(|(_, r)| r.hidden && which(r))
            .map(|(id, r)| (r.when(), id.clone()))
            .collect();
        hidden.sort();
        let skipped = hidden.len().saturating_sub(count);
        let shown = hidden.split_off(skipped);
        for (_, id) in &shown {
            if let Some(record) = conversation.records.get_mut(id) {
                record.hidden = false;
            }
        }
        shown
            .iter()
            .map(|(_, id)| conversation.render(id))
            .collect()
    }

    /// The conversations with messages to write.
    pub fn changed(&self) -> Vec<BareJid> {
        self.conversations
            .iter()
            .filter(|(_, c)| !c.changed.is_empty())
            .map(|(jid, _)| jid.clone())
            .collect()
    }

    /// The messages that changed since this was last asked.
    pub fn take_changed(&mut self, conversation: &BareJid) -> Vec<SavedRecord> {
        let Some(conversation) = self.conversations.get_mut(conversation) else {
            return Vec::new();
        };
        std::mem::take(&mut conversation.changed)
            .iter()
            .filter_map(|id| SavedRecord::of(conversation.records.get(id)?))
            .collect()
    }

    /// Every message of a conversation, oldest first.
    pub fn saved(&self, conversation: &BareJid) -> Vec<SavedRecord> {
        let records = self.conversations.get(conversation).map(|c| &c.records);
        let mut saved: Vec<SavedRecord> = records
            .into_iter()
            .flat_map(|records| records.values())
            .filter_map(SavedRecord::of)
            .collect();
        saved.sort_by_key(|r| (r.at, r.order));
        saved
    }

    pub fn forget(&mut self, conversation: &BareJid) {
        self.conversations.remove(conversation);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use caelum_omemo::payload::{FileCipher, FileKey};
    use tokio_xmpp::parsers::hashes::{Algo, Hash};

    use super::*;
    use crate::parse::{Action, Parsed};

    const ME: &str = "me@example.org";
    const BO: &str = "bo@example.org";

    fn bo() -> BareJid {
        BareJid::new(BO).unwrap()
    }

    fn parsed(id: &str, sender: &str, at: i64, action: Action) -> Parsed {
        let mut message = Message::text(id, sender, format!("text of {id}"), at);
        message.own = sender == ME;
        Parsed {
            stanza_id: Some(id.to_owned()),
            archive_id: Some(format!("arch-{id}")),
            ..Parsed::own(bo(), false, message, action)
        }
    }

    /// What the next run knows, from its files' text.
    fn next_run(t: &Timelines) -> Timelines {
        let json = serde_json::to_vec(&t.saved(&bo())).unwrap();
        let mut next = Timelines::default();
        next.restore(&bo(), false, serde_json::from_slice(&json).unwrap());
        next
    }

    fn ids(messages: &[Message]) -> Vec<&str> {
        messages.iter().map(|m| m.id.as_str()).collect()
    }

    #[test]
    fn a_message_is_the_same_in_the_next_run() {
        let mut t = Timelines::default();
        t.apply(parsed("a", BO, 1, Action::New));
        let mut picture = parsed("b", ME, 2, Action::New);
        picture.message.attachment = Some(Attachment {
            name: "cat.png".into(),
            ..Default::default()
        });
        picture.message.formatted = Some(caelum_core::markup::Rich::default());
        picture.media = Some(Remote {
            key: Some(FileKey {
                cipher: FileCipher::Aes256Gcm,
                key: vec![1; 32].into(),
                iv: vec![2; 12],
            }),
            hash: Some(Hash::new(Algo::Sha_256, vec![3; 32])),
            size: Some(9),
            ..Remote::link("https://example.org/cat")
        });
        let mut file = Described::named("f");
        file.thumbnail = Some(Arc::new(vec![4; 10]));
        picture.file = Some(file);
        picture.reply = Some(ReplyRef {
            id: "a".into(),
            quote: None,
        });
        t.apply(picture);
        t.apply(parsed(
            "r",
            BO,
            3,
            Action::Reactions {
                target: "b".into(),
                keys: vec!["👍".into()],
            },
        ));
        t.receipt(&bo(), "b", MessageState::Read);

        let mut next = next_run(&t);
        let shown = next.reveal(&bo(), 10);
        assert_eq!(ids(&shown), ["a", "b"]);
        let before = &t.conversations[&bo()];
        assert_eq!(shown, [before.render("a"), before.render("b")]);
        assert_eq!(shown[1].state, MessageState::Read);
        assert_eq!(shown[1].reactions.len(), 1);
        assert_eq!(shown[1].reply_to.as_ref().unwrap().body, "text of a");
        assert_eq!(next.media(&bo(), "b"), t.media(&bo(), "b"));
        assert_eq!(next.thumbnail(&bo(), "b"), t.thumbnail(&bo(), "b"));
        assert_eq!(next.saved(&bo()), t.saved(&bo()));
    }

    #[test]
    fn the_latest_show_first() {
        let mut t = Timelines::default();
        for (at, id) in ["a", "b", "c", "d"].into_iter().enumerate() {
            // The last two in the same moment.
            t.apply(parsed(id, BO, at.min(2) as i64, Action::New));
        }
        let mut next = next_run(&t);
        assert!(next.is_hidden(&bo(), "d"));
        assert_eq!(ids(&next.reveal(&bo(), 2)), ["c", "d"]);
        assert_eq!(ids(&next.reveal(&bo(), 1)), ["b"]);
        assert!(next.has_hidden(&bo()));
        assert_eq!(ids(&next.reveal(&bo(), 5)), ["a"]);
        assert!(!next.has_hidden(&bo()));
        assert!(next.reveal(&bo(), 5).is_empty());
    }

    #[test]
    fn what_the_archive_brings_again_shows() {
        let mut t = Timelines::default();
        t.apply(parsed("a", BO, 1, Action::New));
        let mut next = next_run(&t);
        assert_eq!(
            next.latest_archive_id(&bo()),
            Some(("arch-a".to_owned(), true))
        );
        // Changes to it do not show it.
        next.apply(parsed(
            "x",
            BO,
            2,
            Action::Correction { target: "a".into() },
        ));
        assert!(next.is_hidden(&bo(), "a"));
        let shown = next.apply(parsed("a", BO, 1, Action::New));
        assert_eq!(shown[0].body, "text of x");
        assert!(!next.is_hidden(&bo(), "a"));
        assert_eq!(
            next.latest_archive_id(&bo()),
            Some(("arch-a".to_owned(), false))
        );
    }

    #[test]
    fn what_was_being_sent_failed() {
        let mut t = Timelines::default();
        let mut sending = parsed("a", ME, 1, Action::New);
        sending.message.state = MessageState::Sending;
        t.apply(sending);
        let mut next = next_run(&t);
        assert_eq!(next.reveal(&bo(), 1)[0].state, MessageState::Failed);
        // It did go out.
        let shown = next.apply(parsed("a", ME, 1, Action::New));
        assert_eq!(shown[0].state, MessageState::Sent);
    }

    #[test]
    fn what_could_not_be_read_is_not_kept() {
        let mut t = Timelines::default();
        let mut unread = parsed("a", BO, 1, Action::New);
        unread.message.kind = MessageKind::Undecryptable;
        t.apply(unread);
        assert!(t.saved(&bo()).is_empty());
        assert!(t.take_changed(&bo()).is_empty());
    }
}
