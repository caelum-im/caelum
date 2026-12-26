// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! The messages of each conversation, those seen this session and those kept
//! from before (see `saved` and `crate::messages`), so that later
//! stanzas can change them: corrections (XEP-0308), retractions (XEP-0424)
//! and reactions (XEP-0444), and so replies (XEP-0461) can quote them.
//!
//! XMPP refers to a message by its stanza `id` in one-to-one chats and by
//! the room-assigned stanza id in group chats, while the UI knows each
//! message by one stable id. This module keeps every id a message is known
//! by. An action may arrive before its message, as when history is paged
//! backwards, so actions on unknown messages wait until the message shows
//! up.
//!
//! Threads (XEP-0201) are in `threads`.

mod saved;
mod threads;

pub use saved::SavedRecord;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use caelum_core::markup::Rich;
use caelum_core::{
    CallCourse, CallOutcome, CallRecord, Message, MessageKind, MessageState, Reaction, Reader,
    ReplyPreview, now_ms,
};
use tokio_xmpp::jid::BareJid;

use crate::calls::CallSaid;
use crate::index::Known;
use crate::parse::{Action, Parsed, ReplyRef};
use crate::sharing::{Described, Remote};
use crate::stickers::PackRef;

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
    /// Where the files are of messages not seen yet, by the id they refer
    /// to.
    sources: HashMap<String, Vec<Parsed>>,
    /// How far the others in a group chat read.
    read: Vec<Read>,
    group: bool,
    /// The threads (XEP-0201) of its messages, by their ids.
    threads: HashMap<String, threads::Thread>,
    /// The thread each message starts, by the message's id.
    roots: HashMap<String, String>,
    /// What each thread kept from before starts with, by the thread's id:
    /// a message that may not be loaded. `None` until that was read.
    starts: Option<HashMap<String, String>>,
    /// The last [`Record::order`] given.
    order: u64,
    /// The records to write, by the id the UI knows.
    changed: HashSet<String>,
}

/// Someone who writes, reacts or reads in a conversation.
#[derive(Clone, Debug)]
pub struct Author {
    pub sender: String,
    /// Their id in the room (XEP-0421), where the room sets it.
    pub occupant_id: Option<String>,
}

impl Author {
    /// The same person by their id in the room where it sets one, as a
    /// nickname may change hands (XEP-0421), else by their address.
    fn is(&self, sender: &str, occupant_id: Option<&str>) -> bool {
        match (self.occupant_id.as_deref(), occupant_id) {
            (Some(theirs), Some(id)) => theirs == id,
            _ => self.sender == sender,
        }
    }
}

/// How far someone read.
struct Read {
    author: Author,
    reader: Reader,
    /// The id of the last message they saw; `None` where they wrote
    /// something since, which shows that they read what came before.
    target: Option<String>,
    at: i64,
}

/// Someone's reactions to a message.
struct Reacted {
    author: Author,
    own: bool,
    keys: Vec<String>,
    /// When they set them.
    at: i64,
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
    /// The message it answers, kept when it is deleted: a thread may start
    /// there.
    answers: Option<String>,
    /// The thread it is in.
    thread: Option<String>,
    /// Where the attachment can be downloaded.
    media: Option<Remote>,
    /// What the message said of its file.
    file: Option<Described>,
    /// The same of its further files.
    more: Vec<(Option<Remote>, Described)>,
    /// The pack of a sticker.
    pack: Option<PackRef>,
    /// The messages that brought the file's address, which show as part of
    /// this one.
    links: Vec<Link>,
    /// When the correction now shown was sent.
    corrected_at: i64,
    /// Each person's reactions, in the order they first reacted.
    reactions: Vec<Reacted>,
    /// How the call went, if it is one.
    call: CallCourse,
    /// Its place among those sent in the same millisecond.
    order: u64,
    /// It is as an earlier run kept it: nothing brought it since.
    kept: bool,
    /// The UI does not have it yet.
    hidden: bool,
}

/// A message that shows as part of another.
struct Link {
    stanza_id: Option<String>,
    /// The id the conversation's archive knows it by.
    archive_id: Option<String>,
    at: i64,
}

struct Waiting {
    author: Author,
    own: bool,
    at: i64,
    action: Action,
    body: String,
    formatted: Option<Rich>,
}

impl Timelines {
    /// Applies a parsed message to its conversation and returns the
    /// messages to show again.
    pub fn apply(&mut self, parsed: Parsed) -> Vec<Message> {
        let conversation = self
            .conversations
            .entry(parsed.conversation.clone())
            .or_default();
        let sender = parsed.message.sender_id.clone();
        let at = parsed.message.timestamp_ms;
        match parsed.action {
            Action::New => conversation.add(parsed),
            Action::Source { .. } => conversation.attach(parsed),
            action => {
                let target = match &action {
                    Action::Correction { target }
                    | Action::Retraction { target }
                    | Action::Moderation { target }
                    | Action::Reactions { target, .. }
                    | Action::Call { target, .. } => target.clone(),
                    Action::New | Action::Source { .. } => unreachable!(),
                };
                let waiting = Waiting {
                    author: Author {
                        sender,
                        occupant_id: parsed.occupant_id,
                    },
                    own: parsed.message.own,
                    at,
                    action,
                    body: parsed.message.body,
                    formatted: parsed.message.formatted,
                };
                match conversation.ids.get(&target).cloned() {
                    Some(id) => {
                        if conversation.act(&id, waiting) {
                            conversation.render_with_replies(&id)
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
        conversation.changed.extend(changed.iter().cloned());
        changed.iter().map(|id| conversation.render(id)).collect()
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
    ) -> Option<Message> {
        let conversation = self.conversations.get_mut(conversation)?;
        let known = &mut conversation.records.get_mut(id)?.message.state;
        // The receipt may come before the server's word.
        if !(known.is_receipt() && state == MessageState::Sent) {
            *known = state;
        }
        conversation.changed.insert(id.to_owned());
        Some(conversation.render(id))
    }

    /// Notes the recipient's receipt for the own message `id`, as the UI
    /// does: `Read` also counts for those before it.
    pub fn receipt(&mut self, conversation: &BareJid, id: &str, state: MessageState) {
        let Some(conversation) = self.conversations.get_mut(conversation) else {
            return;
        };
        let Some(id) = conversation.ids.get(id) else {
            return;
        };
        let Some(until) = conversation.records.get(id).map(Record::when) else {
            return;
        };
        for (other, record) in &mut conversation.records {
            let counts = other == id || state == MessageState::Read && record.when() < until;
            let further = match record.message.state {
                MessageState::Sent => true,
                MessageState::Delivered => state == MessageState::Read,
                _ => false,
            };
            if counts && further && record.message.own {
                record.message.state = state;
                conversation.changed.insert(other.clone());
            }
        }
    }

    /// Where a message's attachment can be downloaded, or the one of its
    /// files that `id` names.
    pub fn media(&self, conversation: &BareJid, id: &str) -> Option<Remote> {
        let record = self.record(conversation, id)?;
        match caelum_core::file_of(id).1 {
            0 => record.media.clone(),
            further => record.more.get(further - 1)?.0.clone(),
        }
    }

    /// The small picture that a message holds of the same.
    pub fn thumbnail(&self, conversation: &BareJid, id: &str) -> Option<Arc<Vec<u8>>> {
        let record = self.record(conversation, id)?;
        let described = match caelum_core::file_of(id).1 {
            0 => record.file.as_ref()?,
            further => &record.more.get(further - 1)?.1,
        };
        described.thumbnail.clone()
    }

    /// The pack a sticker says it is from.
    pub fn sticker_pack(&self, conversation: &BareJid, id: &str) -> Option<PackRef> {
        self.record(conversation, id)?.pack.clone()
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
            self.touch(conversation, id);
        }
    }

    fn touch(&mut self, conversation: &BareJid, id: &str) {
        if let Some(conversation) = self.conversations.get_mut(conversation) {
            conversation.changed.insert(id.to_owned());
        }
    }

    /// The messages of `conversation` known here that hold every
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
                        ) && caelum_core::matches_query(&m.body, query)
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

    /// The user's reactions to a message.
    pub fn own_reactions(&self, conversation: &BareJid, id: &str) -> Vec<String> {
        self.record(conversation, id)
            .and_then(|r| r.reactions.iter().find(|r| r.own))
            .map(|r| r.keys.clone())
            .unwrap_or_default()
    }

    /// Records that someone in a group chat read up to the message the room
    /// knows as `target`. Returns the messages to show again.
    pub fn read_up_to(
        &mut self,
        conversation: &BareJid,
        author: Author,
        reader: Reader,
        target: String,
        at: i64,
    ) -> Vec<Message> {
        self.conversations
            .entry(conversation.clone())
            .or_default()
            .read_up_to(author, reader, Some(target), at)
            .into_iter()
            .collect()
    }

    /// The archive id of the latest message in a conversation that has
    /// one: what a displayed marker for all of it names (XEP-0490). And
    /// whether it is only known from an earlier run, so that the archive may
    /// have later ones.
    pub fn latest_archive_id(&self, conversation: &BareJid) -> Option<(String, bool)> {
        self.conversations
            .get(conversation)?
            .records
            .values()
            .filter(|r| r.message.kind != MessageKind::Redacted)
            .flat_map(|r| {
                std::iter::once((r.message.timestamp_ms, &r.archive_id, r.kept)).chain(
                    r.links
                        .iter()
                        .map(|link| (link.at, &link.archive_id, r.kept)),
                )
            })
            .filter_map(|(at, id, kept)| Some((at, id.as_ref()?, kept)))
            .max_by_key(|(at, ..)| *at)
            .map(|(_, id, kept)| (id.clone(), kept))
    }

    /// The ids of the messages that show as part of `id`, as for
    /// [`Timelines::reference`].
    pub fn link_references(&self, conversation: &BareJid, id: &str, group: bool) -> Vec<String> {
        self.record(conversation, id)
            .map(|r| {
                r.links
                    .iter()
                    .filter_map(|link| match group {
                        true => link.archive_id.clone(),
                        false => link.stanza_id.clone(),
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Records that the own message `link` brought the address of the file
    /// of message `id`.
    pub fn link_sent(&mut self, conversation: &BareJid, id: &str, link: &str, at: i64) {
        if let Some(conversation) = self.conversations.get_mut(conversation) {
            conversation.link(id, Some(link.to_owned()), None, at);
        }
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
            .filter(|r| match r.shown().kind {
                MessageKind::Call(call) => call.outcome == CallOutcome::Unanswered,
                _ => true,
            })
            .count();
        Some(unread as u64)
    }

    /// The conversation with a call.
    pub fn with_call(&self, id: &str) -> Option<&BareJid> {
        let is_call = |r: &Record| matches!(r.message.kind, MessageKind::Call(_));
        let mut all = self.conversations.iter();
        all.find(|(_, c)| c.records.get(id).is_some_and(is_call))
            .map(|(jid, _)| jid)
    }

    /// A call as it shows now, and how it went.
    pub fn call(&self, conversation: &BareJid, id: &str) -> Option<(Message, CallOutcome)> {
        let message = self.record(conversation, id)?.shown();
        match message.kind {
            MessageKind::Call(call) => Some((message, call.outcome)),
            _ => None,
        }
    }

    fn record(&self, conversation: &BareJid, id: &str) -> Option<&Record> {
        let conversation = self.conversations.get(conversation)?;
        let id = conversation.ids.get(caelum_core::file_of(id).0)?;
        conversation.records.get(id)
    }
}

impl Record {
    /// Whether it is by `author`.
    fn sent_by(&self, author: &Author) -> bool {
        author.is(&self.message.sender_id, self.occupant_id.as_deref())
    }

    /// The message itself as it shows now: what is said of a call changes
    /// with time.
    fn shown(&self) -> Message {
        let mut message = self.message.clone();
        if let MessageKind::Call(CallRecord { video, .. }) = message.kind {
            let outcome = self.call.outcome(message.timestamp_ms, now_ms());
            let call = CallRecord { video, outcome };
            message.body = call.text(message.own);
            message.kind = MessageKind::Call(call);
        }
        message
    }

    /// Its place in the conversation.
    fn when(&self) -> (i64, u64) {
        (self.message.timestamp_ms, self.order)
    }

    fn remove_files(&mut self) {
        self.message.attachment = None;
        self.message.more_files.clear();
        self.media = None;
        self.file = None;
        self.more.clear();
    }
}

impl Conversation {
    fn add(&mut self, parsed: Parsed) -> Vec<Message> {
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
            let before = SavedRecord::of(record);
            record.kept = false;
            record.hidden = false;
            record.stanza_id = record.stanza_id.take().or(parsed.stanza_id);
            record.room_id = record.room_id.take().or(parsed.room_id);
            record.archive_id = record.archive_id.take().or(parsed.archive_id);
            record.occupant_id = record.occupant_id.take().or(parsed.occupant_id);
            if record.message.kind != MessageKind::Redacted {
                record.media = record.media.take().or(parsed.media);
                record.file = record.file.take().or(parsed.file);
                if record.more.is_empty() {
                    record.more = parsed.more;
                    record.message.more_files = parsed.message.more_files;
                }
                record.pack = record.pack.take().or(parsed.pack);
            }
            if matches!(
                record.message.state,
                MessageState::Sending | MessageState::Failed
            ) {
                record.message.state = parsed.message.state;
            }
            if SavedRecord::of(record) != before {
                self.changed.insert(id.clone());
            }
            for i in &ids {
                self.ids.entry(i.clone()).or_insert_with(|| id.clone());
            }
            return self.resolve(&ids, &id);
        }

        let wrote = (parsed.group && !parsed.message.own).then(|| {
            let author = Author {
                sender: parsed.message.sender_id.clone(),
                occupant_id: parsed.occupant_id.clone(),
            };
            let reader = Reader {
                id: parsed.message.sender_id.clone(),
                name: parsed.message.sender_name.clone(),
                avatar: None,
            };
            (author, reader, parsed.message.timestamp_ms)
        });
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
        let (thread, at) = (parsed.thread.clone(), parsed.message.timestamp_ms);
        self.group = parsed.group;
        self.order += 1;
        self.changed.insert(id.clone());
        self.records.insert(
            id.clone(),
            Record {
                message: parsed.message,
                stanza_id: parsed.stanza_id,
                room_id: parsed.room_id,
                archive_id: parsed.archive_id,
                occupant_id: parsed.occupant_id,
                answers: parsed.reply.as_ref().map(|reply| reply.id.clone()),
                reply: parsed.reply,
                thread: parsed.thread,
                media: parsed.media,
                file: parsed.file,
                more: parsed.more,
                pack: parsed.pack,
                links: Vec::new(),
                corrected_at: i64::MIN,
                reactions: Vec::new(),
                call: CallCourse::default(),
                order: self.order,
                kept: false,
                hidden: false,
            },
        );
        for i in &ids {
            self.ids.entry(i.clone()).or_insert_with(|| id.clone());
        }
        let mut around = match &thread {
            Some(thread) => self.join_thread(&id, thread, at),
            None => Vec::new(),
        };
        // Whoever writes has read what came before.
        let read = wrote.map(|(author, reader, at)| self.read_up_to(author, reader, None, at));
        let mut out = self.resolve(&ids, &id);
        out.extend(read.into_iter().flatten().filter(|m| m.id != id));
        around.retain(|other| !out.iter().any(|m| m.id == *other));
        out.extend(around.iter().map(|other| self.render(other)));
        out
    }

    /// Moves someone's marker to the message `target` names, or away.
    /// Returns the messages to show again.
    fn read_up_to(
        &mut self,
        author: Author,
        reader: Reader,
        target: Option<String>,
        at: i64,
    ) -> Vec<Message> {
        let known = self
            .read
            .iter()
            .position(|r| r.author.is(&author.sender, author.occupant_id.as_deref()));
        // The archive brings older ones, when history is paged backwards.
        if known.is_some_and(|ix| self.read[ix].at > at) {
            return Vec::new();
        }
        let before = known.and_then(|ix| self.read.remove(ix).target);
        let mut changed: Vec<String> = [&before, &target]
            .into_iter()
            .flatten()
            .filter_map(|target| self.ids.get(target).cloned())
            .collect();
        changed.dedup();
        self.read.push(Read {
            author,
            reader,
            target,
            at,
        });
        changed.iter().map(|id| self.render(id)).collect()
    }

    /// Applies the actions and replies that waited for message `id`, known
    /// by `ids`, and returns everything to show again.
    fn resolve(&mut self, ids: &[String], id: &str) -> Vec<Message> {
        let mut waiting: Vec<Waiting> = ids
            .iter()
            .filter_map(|i| self.waiting.remove(i))
            .flatten()
            .collect();
        waiting.sort_by_key(|w| w.at);
        for action in waiting {
            self.act(id, action);
        }
        let mut shown: Vec<String> = ids
            .iter()
            .filter_map(|i| self.unresolved_replies.remove(i))
            .flatten()
            .collect();
        // Threads that turn out to start with this message.
        let threads: Vec<String> = shown
            .iter()
            .filter_map(|reply| self.records.get(reply)?.thread.clone())
            .collect();
        for thread in threads {
            for other in self.settle_thread(&thread) {
                if !shown.contains(&other) {
                    shown.push(other);
                }
            }
        }
        shown.retain(|other| other != id);
        let mut out = vec![self.render(id)];
        out.extend(shown.iter().map(|other| self.render(other)));
        let sources: Vec<Parsed> = ids
            .iter()
            .filter_map(|i| self.sources.remove(i))
            .flatten()
            .collect();
        for source in sources {
            out.extend(self.attach(source));
        }
        out
    }

    /// Takes the address of a file from the message `parsed`, which then
    /// does not show by itself. It does when the file is not of the
    /// message it names.
    fn attach(&mut self, mut parsed: Parsed) -> Vec<Message> {
        let Action::Source { target, file } = &parsed.action else {
            return Vec::new();
        };
        let Some(id) = self.ids.get(target).cloned() else {
            let target = target.clone();
            self.sources.entry(target).or_default().push(parsed);
            return Vec::new();
        };
        let Some(record) = self.records.get_mut(&id) else {
            return Vec::new();
        };
        let author = Author {
            sender: parsed.message.sender_id.clone(),
            occupant_id: parsed.occupant_id.clone(),
        };
        if record.sent_by(&author) {
            if record.message.kind == MessageKind::Redacted {
                return Vec::new();
            }
            let first = record.file.as_ref().map(|file| (&mut record.media, file));
            let more = record.more.iter_mut().map(|(media, file)| (media, &*file));
            let mut files = first.into_iter().chain(more);
            if let Some((media, described)) = files.find(|(_, f)| f.is(file.as_deref())) {
                let missing = media.is_none();
                if missing {
                    *media = parsed.media.take().map(|remote| described.at(remote));
                }
                let at = parsed.message.timestamp_ms;
                self.link(&id, parsed.stanza_id, parsed.archive_id, at);
                return match missing {
                    true => vec![self.render(&id)],
                    false => Vec::new(),
                };
            }
        }
        parsed.action = Action::New;
        self.add(parsed)
    }

    /// Makes a message known by these ids part of message `id`.
    fn link(&mut self, id: &str, stanza_id: Option<String>, archive_id: Option<String>, at: i64) {
        let Some(record) = self.records.get_mut(id) else {
            return;
        };
        self.changed.insert(id.to_owned());
        for i in [&stanza_id, &archive_id].into_iter().flatten() {
            self.ids.entry(i.clone()).or_insert_with(|| id.to_owned());
        }
        let known = record.links.iter_mut().find(|link| {
            link.stanza_id.is_some() && link.stanza_id == stanza_id
                || link.archive_id.is_some() && link.archive_id == archive_id
        });
        match known {
            Some(link) => {
                link.stanza_id = link.stanza_id.take().or(stanza_id);
                link.archive_id = link.archive_id.take().or(archive_id);
            }
            None => record.links.push(Link {
                stanza_id,
                archive_id,
                at,
            }),
        }
    }

    /// Applies an action to message `id`. Returns whether it changed.
    fn act(&mut self, id: &str, action: Waiting) -> bool {
        let changed = self.change(id, action);
        if changed {
            self.changed.insert(id.to_owned());
        }
        changed
    }

    fn change(&mut self, id: &str, action: Waiting) -> bool {
        let Some(record) = self.records.get_mut(id) else {
            return false;
        };
        let by_sender = record.sent_by(&action.author);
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
                record.remove_files();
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
                if retracted || room != Some(action.author.sender.as_str()) {
                    return false;
                }
                record.message.kind = MessageKind::Redacted;
                record.message.body = match action.body.trim() {
                    "" => "Removed by a moderator".to_owned(),
                    reason => format!("Removed by a moderator: {reason}"),
                };
                record.message.formatted = None;
                record.message.edited = false;
                record.remove_files();
                record.reply = None;
                record.reactions.clear();
            }
            Action::Reactions { keys, .. } => {
                if retracted {
                    return false;
                }
                let author = &action.author;
                match record
                    .reactions
                    .iter_mut()
                    .find(|r| r.author.is(&author.sender, author.occupant_id.as_deref()))
                {
                    Some(entry) if entry.at > action.at => return false,
                    Some(entry) => {
                        entry.keys = keys;
                        entry.at = action.at;
                        entry.own = action.own;
                        entry.author = action.author;
                    }
                    None => record.reactions.push(Reacted {
                        author: action.author,
                        own: action.own,
                        keys,
                        at: action.at,
                    }),
                }
                record.reactions.retain(|r| !r.keys.is_empty());
            }
            Action::Call { said, .. } => {
                if !matches!(record.message.kind, MessageKind::Call(_)) {
                    return false;
                }
                let before = record.call;
                match said {
                    CallSaid::Taken => record.call.taken_at(action.at),
                    CallSaid::Over => record.call.over_at(action.at),
                    CallSaid::Declined => record.call.declined = true,
                    CallSaid::Replaced => record.call.replaced = true,
                    CallSaid::Proposed { .. } => {}
                }
                return record.call != before;
            }
            Action::New | Action::Source { .. } => return false,
        }
        true
    }

    /// Message `id`, the replies that quote it, and the one that starts its
    /// thread, which shows the latest there.
    fn render_with_replies(&self, id: &str) -> Vec<Message> {
        let mut out = vec![self.render(id)];
        out.extend(self.start_of_thread(id).map(|root| self.render(root)));
        out.extend(
            self.records
                .iter()
                .filter(|(_, r)| {
                    r.reply.as_ref().is_some_and(|reply| {
                        self.ids.get(&reply.id).map(String::as_str) == Some(id)
                    })
                })
                .map(|(reply, _)| self.render(reply)),
        );
        out
    }

    /// The message as the UI shows it.
    fn render(&self, id: &str) -> Message {
        let record = &self.records[id];
        let mut message = record.shown();
        message.reactions = Vec::new();
        for reacted in &record.reactions {
            for key in &reacted.keys {
                match message.reactions.iter_mut().find(|r| &r.key == key) {
                    Some(reaction) => {
                        reaction.count += 1;
                        reaction.own |= reacted.own;
                    }
                    None => message.reactions.push(Reaction {
                        key: key.clone(),
                        count: 1,
                        own: reacted.own,
                    }),
                }
            }
        }
        let mut readers: Vec<&Read> = self
            .read
            .iter()
            .filter(|read| {
                let target = read.target.as_ref().and_then(|t| self.ids.get(t));
                target.is_some_and(|target| target == id)
            })
            .collect();
        readers.sort_by_key(|read| read.at);
        message.read_by = readers
            .into_iter()
            .map(|read| read.reader.clone())
            .collect();
        self.show_thread(id, record, &mut message);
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
        t.apply(parsed("m1", FRIEND, "helo", 1, Action::New));
        let out = t.apply(parsed(
            "m2",
            FRIEND,
            "hello",
            2,
            Action::Correction {
                target: "m1".into(),
            },
        ));
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].id, "m1");
        assert_eq!(out[0].body, "hello");
        assert!(out[0].edited);
        // Someone else cannot correct it.
        let out = t.apply(parsed(
            "m3",
            ME,
            "pwned",
            3,
            Action::Correction {
                target: "m1".into(),
            },
        ));
        assert!(out.is_empty());
        assert_eq!(t.get(&room(), "m1").unwrap().body, "hello");
    }

    #[test]
    fn actions_wait_for_their_message() {
        let mut t = Timelines::default();
        // Paging backwards: the newer actions arrive first.
        t.apply(parsed(
            "r1",
            ME,
            "",
            3,
            Action::Reactions {
                target: "m1".into(),
                keys: vec!["👍".into()],
            },
        ));
        t.apply(parsed(
            "c1",
            FRIEND,
            "fixed",
            2,
            Action::Correction {
                target: "m1".into(),
            },
        ));
        let out = t.apply(parsed("m1", FRIEND, "fxed", 1, Action::New));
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
        t.apply(parsed("m1", FRIEND, "hi", 1, Action::New));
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
        t.apply(react(&["👍", "🎉"], FRIEND, 2));
        let out = t.apply(react(&["👍"], ME, 3));
        assert_eq!(out[0].reactions.len(), 2);
        assert_eq!(out[0].reactions[0].count, 2);
        assert!(out[0].reactions[0].own);
        let out = t.apply(react(&[], FRIEND, 4));
        assert_eq!(out[0].reactions.len(), 1);
        assert_eq!(t.own_reactions(&room(), "m1"), vec!["👍".to_owned()]);
    }

    #[test]
    fn retraction_deletes_and_copies_keep_changes() {
        let mut t = Timelines::default();
        t.apply(parsed("m1", FRIEND, "oops", 1, Action::New));
        t.apply(parsed(
            "m2",
            FRIEND,
            "",
            2,
            Action::Retraction {
                target: "m1".into(),
            },
        ));
        // The archive copy arrives later and must not bring the text back.
        let out = t.apply(parsed("m1", FRIEND, "oops", 1, Action::New));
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
        let out = t.apply(reply);
        assert_eq!(out[0].reply_to.as_ref().unwrap().body, "lunch?");
        let mut original = parsed("m1", FRIEND, "lunch at noon?", 1, Action::New);
        original.message.sender_name = "Friend".into();
        let out = t.apply(original);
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
        t.apply(echo.clone());
        assert_eq!(t.reference(&room(), "o1", true), None);
        // The room reflects it with its own stanza id.
        let mut reflected = echo;
        reflected.message.state = MessageState::Sent;
        reflected.room_id = Some("sid-9".into());
        let out = t.apply(reflected);
        assert_eq!(out[0].state, MessageState::Sent);
        assert_eq!(t.reference(&room(), "o1", true).as_deref(), Some("sid-9"));
        assert_eq!(t.correction_reference(&room(), "o1").as_deref(), Some("o1"));
    }

    #[test]
    fn retracting_attachment_removes_media() {
        let mut t = Timelines::default();
        let mut photo = parsed("m1", FRIEND, "", 1, Action::New);
        photo.message.attachment = Some(caelum_core::Attachment {
            kind: caelum_core::AttachmentKind::Image,
            name: "test.jpg".into(),
            ..Default::default()
        });
        photo.media = Some(Remote::link("https://example.org/test.jpg"));
        t.apply(photo);
        let out = t.apply(parsed(
            "m2",
            FRIEND,
            "",
            2,
            Action::Retraction {
                target: "m1".into(),
            },
        ));
        assert_eq!(out[0].kind, MessageKind::Redacted);
        assert_eq!(out[0].attachment, None);
        assert_eq!(t.media(&room(), "m1"), None);
        t.set_media(&room(), "m1", Remote::link("https://example.org/late.jpg"));
        assert_eq!(t.media(&room(), "m1"), None);
    }

    #[test]
    fn a_files_address_may_come_in_a_message_of_its_own() {
        let photo = |id: &str| {
            let mut p = parsed(id, FRIEND, "Look", 1, Action::New);
            p.message.attachment = Some(caelum_core::Attachment::default());
            p.file = Some(Described::default());
            p
        };
        let source = |id: &str, sender: &str, target: &str| {
            let action = Action::Source {
                target: target.into(),
                file: None,
            };
            let mut p = parsed(id, sender, "", 2, action);
            p.message.attachment = Some(caelum_core::Attachment::default());
            p.media = Some(Remote::link("https://example.org/a.jpg"));
            p.archive_id = Some(format!("arch-{id}"));
            p
        };
        let mut t = Timelines::default();
        t.apply(photo("m1"));
        // From someone else, it is a message of theirs.
        let mut theirs = source("x", ME, "m1");
        theirs.message.timestamp_ms = 1;
        let out = t.apply(theirs);
        assert_eq!(out[0].id, "x");
        assert_eq!(t.media(&room(), "m1"), None);
        let out = t.apply(source("s1", FRIEND, "m1"));
        assert_eq!((out.len(), out[0].id.as_str()), (1, "m1"));
        assert!(t.media(&room(), "m1").is_some());
        assert!(t.apply(source("s1", FRIEND, "m1")).is_empty());
        // It is read, deleted and answered with the message.
        assert_eq!(
            t.latest_archive_id(&room()),
            Some(("arch-s1".into(), false))
        );
        assert_eq!(t.link_references(&room(), "m1", false), ["s1"]);
        assert_eq!(t.get(&room(), "s1").unwrap().id, "m1");

        // Paging backwards, the address comes first.
        assert!(t.apply(source("s2", FRIEND, "m2")).is_empty());
        t.apply(photo("m2"));
        assert!(t.media(&room(), "m2").is_some());

        // A file the message did not name has no other place to show.
        let mut second = source("s3", FRIEND, "m1");
        second.action = Action::Source {
            target: "m1".into(),
            file: Some("second".into()),
        };
        assert_eq!(t.apply(second.clone())[0].id, "s3");

        // One it named is part of it, and is deleted with it.
        let mut two = photo("m3");
        two.message.more_files = vec![caelum_core::Attachment::default()];
        two.more = vec![(None, Described::named("second"))];
        let shown = t.apply(two);
        let files: Vec<Message> = shown[0].further_files().collect();
        assert_eq!(caelum_core::file_of(&files[0].id), ("m3", 1));
        assert!(t.media(&room(), &files[0].id).is_none());
        (second.message.id, second.stanza_id) = ("s4".into(), Some("s4".into()));
        second.archive_id = Some("arch-s4".into());
        second.action = Action::Source {
            target: "m3".into(),
            file: Some("second".into()),
        };
        assert_eq!(t.apply(second)[0].id, "m3");
        assert!(t.media(&room(), &files[0].id).is_some());
        assert!(t.media(&room(), "m3").is_none());
        let deleted = Action::Retraction {
            target: "m3".into(),
        };
        let out = t.apply(parsed("r", FRIEND, "", 9, deleted));
        assert!(out[0].more_files.is_empty());
        assert!(t.media(&room(), &files[0].id).is_none());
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
        let mut t = Timelines::default();
        let mut message = group(
            "a1",
            "room@muc.example.org/alice",
            Some("occ-a"),
            Action::New,
        );
        message.message.body = "hi".into();
        t.apply(message);
        // Someone who took Alice's nickname is not Alice.
        let out = t.apply(group(
            "x1",
            "room@muc.example.org/alice",
            Some("occ-m"),
            Action::Retraction {
                target: "sid-a1".into(),
            },
        ));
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
        assert_eq!(t.apply(correction)[0].body, "hello");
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
        assert!(t.apply(fake).is_empty());
        let mut moderation = group(
            "m1",
            ROOM,
            None,
            Action::Moderation {
                target: "sid-a1".into(),
            },
        );
        moderation.message.body = "Spam".into();
        let out = t.apply(moderation);
        assert_eq!(out[0].kind, MessageKind::Redacted);
        assert_eq!(out[0].body, "Removed by a moderator: Spam");
    }

    /// A room message from `nick`, whose id in the room is `occupant`.
    fn said(id: &str, nick: &str, occupant: &str, at: i64, action: Action) -> Parsed {
        let sender = format!("room@muc/{nick}");
        let mut message = Message::text(id, sender, "hi", at);
        message.sender_name = nick.to_owned();
        message.own = occupant == "o-me";
        Parsed {
            occupant_id: Some(occupant.to_owned()),
            room_id: Some(format!("sid-{id}")),
            archive_id: Some(format!("sid-{id}")),
            ..Parsed::own(room(), true, message, action)
        }
    }

    #[test]
    fn a_nickname_passed_on_keeps_reactions_apart() {
        let mut t = Timelines::default();
        t.apply(said("m1", "me", "o-me", 1, Action::New));
        let react = |nick: &str, occupant: &str, keys: &[&str], at| {
            let target = "sid-m1".to_owned();
            let keys = keys.iter().map(|k| k.to_string()).collect();
            said("x", nick, occupant, at, Action::Reactions { target, keys })
        };
        t.apply(react("ann", "o-ann", &["👍"], 2));
        // Ann took another nickname, and Bob hers.
        let out = t.apply(react("bob", "o-ann", &["👍", "🎉"], 3));
        assert_eq!(out[0].reactions[0].count, 1);
        let out = t.apply(react("ann", "o-bob", &["👍"], 4));
        assert_eq!(out[0].reactions[0].count, 2);
        assert!(!out[0].reactions[0].own);
        // The user, under a nickname they have no more.
        let out = t.apply(react("old-me", "o-me", &["👍"], 5));
        assert!(out[0].reactions[0].own);
        assert_eq!(t.own_reactions(&room(), "m1"), ["👍"]);
    }

    #[test]
    fn readers_move_down_the_room() {
        let mut t = Timelines::default();
        for (id, at) in [("m1", 10), ("m2", 20)] {
            t.apply(said(id, "me", "o-me", at, Action::New));
        }
        let mut read = |nick: &str, occupant: &str, target: &str, at| {
            let sender = format!("room@muc/{nick}");
            let reader = Reader {
                id: sender.clone(),
                name: nick.into(),
                avatar: None,
            };
            let author = Author {
                sender,
                occupant_id: Some(occupant.into()),
            };
            t.read_up_to(&room(), author, reader, format!("sid-{target}"), at)
                .into_iter()
                .map(|m| {
                    let names = m.read_by.into_iter().map(|r| r.name);
                    (m.id, names.collect::<Vec<_>>())
                })
                .collect::<Vec<_>>()
        };
        let at = |id: &str, names: &[&str]| {
            (
                id.to_owned(),
                names.iter().map(|n| n.to_string()).collect::<Vec<_>>(),
            )
        };
        assert_eq!(read("ann", "o-ann", "m1", 11), [at("m1", &["ann"])]);
        assert_eq!(read("bob", "o-bob", "m1", 12), [at("m1", &["ann", "bob"])]);
        assert_eq!(
            read("anna", "o-ann", "m2", 21),
            [at("m1", &["bob"]), at("m2", &["anna"])]
        );
        // An older one, from the archive.
        assert_eq!(read("ann", "o-ann", "m1", 11), []);
        // One for a message that comes later.
        assert_eq!(read("cho", "o-cho", "m3", 40), []);
        // Whoever writes has read it all.
        let out = t.apply(said("m3", "bob", "o-bob", 30, Action::New));
        assert_eq!(out[0].read_by[0].name, "cho");
        assert_eq!((out[1].id.as_str(), out[1].read_by.len()), ("m1", 0));
    }
}
