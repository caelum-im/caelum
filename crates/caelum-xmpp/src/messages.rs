// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! The messages of each conversation and the list of chats, kept on this
//! device: they show at once, without a connection, and where the server or
//! the room has no archive.
//!
//! Each conversation has a file of its own, encrypted with the key of the
//! OMEMO state and next to it. As in `index`, what changed lately is in a
//! second, small file, so that a new message need not rewrite the first.
//!
//! The archive stays what history is loaded from while there is a
//! connection, as only it knows what this device missed. The messages kept
//! show until it answers, and when it cannot.

use std::collections::{BTreeMap, HashMap, HashSet};

use anyhow::Result;
use caelum_core::{ConversationId, RoomEvent, TimelineEvent};
use caelum_omemo::Omemo;
use serde::{Deserialize, Serialize};
use tokio_xmpp::jid::BareJid;
use tokio_xmpp::parsers::roster::{Group, Subscription};

use crate::index::digest;
use crate::timeline::SavedRecord;
use crate::{Listed, MAM_PAGE, Session};

/// Messages kept of each conversation, the newest. All of them are in memory
/// once it is used, and in the browser the files are too.
const KEPT: usize = if cfg!(any(target_os = "android", target_family = "wasm")) {
    2_000
} else {
    5_000
};
/// Messages written apart from the rest of a conversation, before they are
/// written with it.
const RECENT: usize = 200;
/// Pages loaded unasked, to close the gap between the newest messages and
/// those kept from before.
const GAP_PAGES: u32 = 20;
const CHATS_FILE: &str = "chats";

/// What is written of the conversations used in this run.
#[derive(Default)]
pub(crate) struct MessageStore {
    files: HashMap<BareJid, Kept>,
    /// The conversations whose latest messages the UI got.
    shown: HashSet<BareJid>,
    /// What [`digest`] gives of the list of chats as written.
    chats: Option<String>,
}

#[derive(Default)]
struct Kept {
    /// What [`digest`] gives of the file with all messages, once there is one.
    written: Option<String>,
    /// What changed since that was written, by id.
    recent: BTreeMap<String, SavedRecord>,
    /// When the newest message an earlier run kept was sent.
    newest: Option<i64>,
}

/// The file of what changed since the one with all of a conversation.
#[derive(Serialize, Deserialize)]
struct Recent<R> {
    /// The file it goes with, by its [`digest`]: once that is written anew,
    /// what is here is in it.
    of: String,
    messages: Vec<R>,
}

fn file(conversation: &BareJid) -> String {
    format!("messages-{}", digest(conversation.as_str().as_bytes()))
}

fn recent_file(conversation: &BareJid) -> String {
    format!("{}-recent", file(conversation))
}

fn read<T: for<'de> Deserialize<'de>>(omemo: &Omemo, name: &str) -> Option<(T, String)> {
    let bytes = match omemo.read_file(name) {
        Ok(bytes) => bytes?,
        Err(e) => {
            log::warn!("reading {name}: {e}");
            return None;
        }
    };
    match serde_json::from_slice(&bytes) {
        Ok(value) => Some((value, digest(&bytes))),
        Err(e) => {
            log::warn!("reading {name}: {e}");
            None
        }
    }
}

fn write(omemo: &Omemo, name: &str, value: &impl Serialize) -> Result<String> {
    let bytes = serde_json::to_vec(value)?;
    omemo.write_file(name, &bytes)?;
    Ok(digest(&bytes))
}

impl Kept {
    /// Reads what is kept of a conversation.
    fn load(omemo: &Omemo, conversation: &BareJid) -> (Self, Vec<SavedRecord>) {
        let Some((mut messages, written)) = read::<Vec<SavedRecord>>(omemo, &file(conversation))
        else {
            return Default::default();
        };
        let mut kept = Self::default();
        if let Some((recent, _)) = read::<Recent<SavedRecord>>(omemo, &recent_file(conversation))
            && recent.of == written
        {
            kept.recent = recent
                .messages
                .into_iter()
                .map(|message| (message.id.clone(), message))
                .collect();
            messages.retain(|message| !kept.recent.contains_key(&message.id));
            messages.extend(kept.recent.values().cloned());
        }
        kept.written = Some(written);
        kept.newest = messages.iter().map(|message| message.at).max();
        (kept, messages)
    }

    /// Writes what changed: apart, or with `all` once it is much.
    fn save(
        &mut self,
        omemo: &Omemo,
        conversation: &BareJid,
        changed: Vec<SavedRecord>,
        all: impl FnOnce() -> Vec<SavedRecord>,
    ) -> Result<()> {
        for message in changed {
            self.recent.insert(message.id.clone(), message);
        }
        if self.recent.is_empty() {
            return Ok(());
        }
        if let Some(of) = self.written.clone()
            && self.recent.len() <= RECENT
        {
            let messages = self.recent.values().collect();
            write(omemo, &recent_file(conversation), &Recent { of, messages })?;
            return Ok(());
        }
        let all = all();
        let newest = &all[all.len().saturating_sub(KEPT)..];
        self.written = Some(write(omemo, &file(conversation), &newest)?);
        self.recent.clear();
        Ok(())
    }
}

/// The list of chats, as it shows before the server tells it.
#[derive(Default, Serialize, Deserialize)]
struct SavedChats {
    contacts: Vec<SavedContact>,
    rooms: Vec<SavedPreview>,
}

#[derive(Serialize, Deserialize)]
struct SavedContact {
    /// The name in the contact list.
    name: Option<String>,
    subscription: String,
    asking: bool,
    groups: Vec<String>,
    #[serde(flatten)]
    preview: SavedPreview,
}

/// What a chat shows in the list of its latest message.
#[derive(Serialize, Deserialize)]
struct SavedPreview {
    jid: String,
    text: Option<String>,
    at: Option<i64>,
    /// The message's id.
    latest: Option<String>,
}

fn subscription_name(subscription: &Subscription) -> &'static str {
    match subscription {
        Subscription::To => "to",
        Subscription::From => "from",
        Subscription::Both => "both",
        Subscription::None | Subscription::Remove => "none",
    }
}

fn subscription_from(name: &str) -> Subscription {
    match name {
        "to" => Subscription::To,
        "from" => Subscription::From,
        "both" => Subscription::Both,
        _ => Subscription::None,
    }
}

impl Session {
    /// Takes up what is kept of a conversation, before anything else about
    /// its messages.
    pub(crate) fn load_messages(&mut self, conversation: &BareJid) {
        self.read_kept_threads(conversation);
        let Some(omemo) = &self.e2e.omemo else { return };
        if self.messages.files.contains_key(conversation) {
            return;
        }
        let (kept, messages) = Kept::load(omemo, conversation);
        self.messages.files.insert(conversation.clone(), kept);
        let group = self.rooms.contains_key(conversation);
        self.timelines.restore(conversation, group, messages);
        // Pictures may have changed since.
        let own = self.avatar_of(&self.own);
        self.timelines
            .set_sender_avatar(conversation, |m| m.own, own.as_deref());
        if !group {
            let theirs = self.avatar_of(conversation);
            self.timelines
                .set_sender_avatar(conversation, |m| !m.own, theirs.as_deref());
        }
    }

    /// Writes the messages that changed, and the list of chats if it did.
    pub(crate) fn save_messages(&mut self) {
        for conversation in self.timelines.changed() {
            self.load_messages(&conversation);
            let Some(omemo) = &self.e2e.omemo else { return };
            let Some(kept) = self.messages.files.get_mut(&conversation) else {
                continue;
            };
            let changed = self.timelines.take_changed(&conversation);
            let all = || self.timelines.saved(&conversation);
            if let Err(e) = kept.save(omemo, &conversation, changed, all) {
                log::warn!("keeping the messages of a chat: {e:#}");
            }
        }
        self.save_chats();
    }

    /// Deletes what is kept of a conversation.
    pub(crate) fn forget_messages(&mut self, conversation: &BareJid) {
        self.timelines.forget(conversation);
        self.messages.files.remove(conversation);
        self.messages.shown.remove(conversation);
        let Some(omemo) = &self.e2e.omemo else { return };
        for name in [recent_file(conversation), file(conversation)] {
            if let Err(e) = omemo.delete_file(&name) {
                log::warn!("deleting the messages of a chat: {e}");
            }
        }
    }

    fn save_chats(&mut self) {
        // Until the server told it, the list is no newer than the one kept.
        if !self.ever_online || !self.answers.roster_ready {
            return;
        }
        let Some(omemo) = &self.e2e.omemo else { return };
        let preview = |jid: &BareJid, text: Option<String>, at| SavedPreview {
            jid: jid.to_string(),
            text,
            at,
            latest: self.latest.get(jid).cloned(),
        };
        let contacts = self
            .roster
            .iter()
            .filter_map(|(jid, chat)| {
                let listed = self.listed.get(jid)?;
                Some(SavedContact {
                    name: listed.name.clone(),
                    subscription: subscription_name(self.subscriptions.get(jid)?).to_owned(),
                    asking: self.asking.contains(jid),
                    groups: listed.groups.iter().map(|g| g.0.clone()).collect(),
                    preview: preview(jid, chat.last_message.clone(), chat.last_activity_ms),
                })
            })
            .collect();
        let mut rooms: Vec<SavedPreview> = self
            .rooms
            .iter()
            .filter_map(|(jid, room)| {
                let (text, at) = room.preview.clone()?;
                Some(preview(jid, Some(text), Some(at)))
            })
            .collect();
        rooms.sort_by(|a, b| a.jid.cmp(&b.jid));
        let chats = SavedChats { contacts, rooms };
        let written = serde_json::to_vec(&chats)
            .map_err(anyhow::Error::from)
            .and_then(|bytes| {
                let now = digest(&bytes);
                if self.messages.chats.as_ref() != Some(&now) {
                    omemo.write_file(CHATS_FILE, &bytes)?;
                }
                Ok(now)
            });
        match written {
            Ok(now) => self.messages.chats = Some(now),
            Err(e) => log::warn!("keeping the list of chats: {e:#}"),
        }
    }

    /// Shows the chats as the last run left them, until the server tells
    /// them anew.
    pub(crate) fn load_chats(&mut self) {
        let Some(omemo) = &self.e2e.omemo else { return };
        let Some((chats, written)) = read::<SavedChats>(omemo, CHATS_FILE) else {
            return;
        };
        self.messages.chats = Some(written);
        for contact in chats.contacts {
            let Ok(jid) = BareJid::new(&contact.preview.jid) else {
                continue;
            };
            let subscription = subscription_from(&contact.subscription);
            self.subscriptions.insert(jid.clone(), subscription);
            let listed = Listed {
                name: contact.name,
                groups: contact.groups.into_iter().map(Group).collect(),
            };
            self.listed.insert(jid.clone(), listed);
            if contact.asking {
                self.asking.insert(jid.clone());
            }
            let mut chat = self.direct_conversation(&jid, &self.name_of(&jid));
            chat.last_message = contact.preview.text;
            chat.last_activity_ms = contact.preview.at;
            if let Some(latest) = contact.preview.latest {
                self.latest.insert(jid.clone(), latest);
            }
            self.roster.insert(jid, chat);
        }
        for preview in chats.rooms {
            let Ok(jid) = BareJid::new(&preview.jid) else {
                continue;
            };
            let Some(room) = self.rooms.get_mut(&jid) else {
                continue;
            };
            room.preview = preview.text.zip(preview.at);
            if let Some(latest) = preview.latest {
                self.latest.insert(jid, latest);
            }
        }
        // Not as the whole list at once, which says that the account is
        // online.
        let chats = self.roster.values().cloned();
        for chat in chats.chain(self.room_conversations()) {
            self.ctx.events.send(RoomEvent::ConversationUpserted(chat));
        }
    }

    /// Whether a conversation's archive can be asked now.
    pub(crate) fn reachable(&self, conversation: &BareJid) -> bool {
        self.online && self.rooms.get(conversation).is_none_or(|r| r.joined)
    }

    /// Shows the latest messages kept of a conversation that opens.
    pub(crate) fn show_kept(&mut self, conversation: &BareJid) {
        self.load_messages(conversation);
        if !self.messages.shown.insert(conversation.clone()) {
            return;
        }
        let kept = self.timelines.reveal(conversation, MAM_PAGE);
        self.show_messages(conversation, kept);
    }

    /// Shows the page of kept messages before those shown, for want of an
    /// archive to ask.
    pub(crate) fn show_older_kept(&mut self, conversation: &BareJid) {
        self.load_messages(conversation);
        let kept = self.timelines.reveal(conversation, MAM_PAGE);
        self.show_messages(conversation, kept);
        self.tell_page_end(conversation);
    }

    /// Tells that no more comes unless asked for, or at all.
    fn tell_page_end(&self, conversation: &BareJid) {
        let more = self.timelines.has_hidden(conversation);
        let complete = self.history.get(conversation).is_some_and(|h| h.complete);
        let id = ConversationId(conversation.to_string());
        self.ctx.events.send(match complete && !more {
            true => TimelineEvent::HistoryExhausted(id),
            false => TimelineEvent::HistoryPageFinished {
                conversation: id,
                thread: None,
                error: None,
            },
        });
    }

    /// Asks the archive for the newest messages of an open conversation, if
    /// it was not asked before.
    pub(crate) async fn ask_archive(&mut self, conversation: &BareJid) -> Result<()> {
        if !self.reachable(conversation) || !self.open.contains(conversation) {
            return Ok(());
        }
        let history = self.history.entry(conversation.clone()).or_default();
        if history.oldest.is_none() && !history.complete && !history.in_flight {
            self.query_archive(conversation.clone()).await?;
        }
        Ok(())
    }

    /// A page of the archive came in, or none will: shows what is kept from
    /// the same time, which the archive may lack, and goes on to the messages
    /// kept.
    pub(crate) async fn archive_answered(&mut self, conversation: &BareJid) -> Result<()> {
        let reached = self.history.get(conversation).and_then(|h| h.reached);
        if let Some(reached) = reached {
            let kept = self.timelines.reveal_since(conversation, reached);
            self.show_messages(conversation, kept);
        }
        if self.history.get(conversation).is_some_and(|h| h.complete) {
            self.tell_page_end(conversation);
        }
        self.publish_waiting(conversation).await?;
        self.page_finished(conversation).await?;
        let Some(history) = self.history.get(conversation) else {
            return Ok(());
        };
        let pages = history.pages;
        if history.complete || history.in_flight || !self.reachable(conversation) {
            return Ok(());
        }
        let newest = self
            .messages
            .files
            .get(conversation)
            .and_then(|kept| kept.newest);
        let gap = newest.is_some_and(|newest| reached.is_none_or(|reached| reached > newest));
        if gap && pages < GAP_PAGES {
            self.query_archive(conversation.clone()).await?;
        }
        Ok(())
    }

    /// Goes on where the conversations that opened without a connection
    /// waited for one.
    pub(crate) async fn catch_up_open(&mut self) -> Result<()> {
        let open: Vec<BareJid> = self.open.iter().cloned().collect();
        for conversation in open {
            if self.reachable(&conversation) {
                self.ask_archive(&conversation).await?;
                self.conversation_opened(&conversation).await?;
            }
        }
        self.fetch_waiting_avatars().await?;
        for conversation in std::mem::take(&mut self.read_offline) {
            self.answer_notification(conversation, None).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use caelum_core::{
        BackendCommand, BackendEvent, ConversationCommand, Message, MessageCommand, now_ms,
    };

    use super::*;
    use crate::muc::Room;
    use crate::parse::{Action, Parsed};
    use crate::tests::test_session;

    fn bo() -> BareJid {
        BareJid::new("bo@example.org").unwrap()
    }

    fn receive(s: &mut Session, chat: &BareJid, group: bool, id: &str, at: i64) {
        let sender = match group {
            true => format!("{chat}/bo"),
            false => chat.to_string(),
        };
        let message = Message::text(id, sender, format!("secret {id}"), at);
        s.touch_conversation(chat, group, &message, true, false);
        s.apply(Parsed::own(chat.clone(), group, message, Action::New));
    }

    fn next_run(
        s: Session,
    ) -> (
        Session,
        async_channel::Receiver<(caelum_core::AccountId, BackendEvent)>,
    ) {
        let (tx, rx) = async_channel::unbounded();
        let (_handle, ctx) = caelum_core::account_channels(
            s.ctx.account.clone(),
            caelum_core::StartMode::Restore,
            tx,
            s.ctx.storage.clone(),
        );
        let mut next = Session::start(ctx).unwrap();
        next.load_rooms();
        next.open_omemo_early();
        next.load_chats();
        (next, rx)
    }

    /// The messages the UI got since, and whether there are no more.
    fn shown(
        rx: &async_channel::Receiver<(caelum_core::AccountId, BackendEvent)>,
    ) -> (Vec<String>, bool) {
        let (mut ids, mut end) = (Vec::new(), false);
        while let Ok((_, event)) = rx.try_recv() {
            match event {
                BackendEvent::Timeline(TimelineEvent::MessagesUpserted { messages, .. }) => {
                    ids.extend(messages.into_iter().map(|m| m.id))
                }
                BackendEvent::Timeline(TimelineEvent::HistoryExhausted(_)) => end = true,
                _ => {}
            }
        }
        (ids, end)
    }

    async fn command(s: &mut Session, command: impl Into<BackendCommand>) -> Result<()> {
        let handled = s.handle(command.into());
        tokio::time::timeout(std::time::Duration::from_secs(5), handled)
            .await
            .expect("no waiting for a connection")
    }

    #[tokio::test]
    async fn chats_open_without_a_connection() {
        let (dir, mut s, _rx) = test_session();
        s.open_omemo();
        let item = tokio_xmpp::parsers::roster::Item {
            jid: bo(),
            name: Some("Bo".into()),
            subscription: Subscription::Both,
            ask: tokio_xmpp::parsers::roster::Ask::None,
            groups: vec![Group("Friends".into())],
            approved: None,
        };
        let roster = tokio_xmpp::parsers::roster::Roster {
            ver: None,
            items: vec![item],
        };
        s.set_roster(roster, true);
        s.ever_online = true;
        s.answers.roster_ready = true;
        for i in 0..40 {
            receive(&mut s, &bo(), false, &format!("m{i}"), i);
            // As the clock has it done.
            s.save_messages();
        }
        // Nothing is readable on disk.
        let account = dir
            .path()
            .join("accounts")
            .join(&s.ctx.account.0)
            .join("omemo");
        for file in std::fs::read_dir(account).unwrap() {
            let bytes = std::fs::read(file.unwrap().path()).unwrap();
            assert!(!bytes.windows(6).any(|w| w == b"secret"));
        }

        let (mut next, rx) = next_run(s);
        let listed = std::iter::from_fn(|| rx.try_recv().ok()).find_map(|(_, event)| match event {
            BackendEvent::Room(RoomEvent::ConversationUpserted(c)) => Some(c),
            _ => None,
        });
        let listed = listed.expect("the chat in the list");
        assert_eq!(listed.name, "Bo");
        assert_eq!(listed.tags, ["Friends"]);
        assert_eq!(listed.last_message.as_deref(), Some("secret m39"));
        assert_eq!(listed.last_activity_ms, Some(39));

        let id = ConversationId(bo().to_string());
        command(&mut next, ConversationCommand::OpenConversation(id.clone()))
            .await
            .unwrap();
        command(&mut next, ConversationCommand::MarkRead(id.clone()))
            .await
            .unwrap();
        let (ids, end) = shown(&rx);
        assert_eq!((ids.len(), ids[0].as_str(), end), (MAM_PAGE, "m10", false));
        command(&mut next, ConversationCommand::LoadOlder(id.clone()))
            .await
            .unwrap();
        let (ids, end) = shown(&rx);
        assert_eq!((ids.len(), ids[0].as_str(), end), (10, "m0", false));
        // The server has no archive: this is all there is.
        next.history.get_mut(&bo()).unwrap().complete = true;
        command(&mut next, ConversationCommand::LoadOlder(id))
            .await
            .unwrap();
        assert_eq!(shown(&rx), (Vec::new(), true));

        // The contact was removed on another device meanwhile.
        next.set_roster(
            tokio_xmpp::parsers::roster::Roster {
                ver: None,
                items: vec![],
            },
            true,
        );
        assert!(next.roster.is_empty());
    }

    #[tokio::test]
    async fn a_change_does_not_show_an_old_message() {
        let (_dir, mut s, _rx) = test_session();
        s.open_omemo();
        receive(&mut s, &bo(), false, "a", 1);
        s.save_messages();
        let (mut next, rx) = next_run(s);
        let mut message = Message::text("r", "bo@example.org", "changed", 2);
        message.timestamp_ms = 2;
        let target = "a".to_owned();
        next.apply(Parsed::own(
            bo(),
            false,
            message,
            Action::Correction { target },
        ));
        assert!(shown(&rx).0.is_empty());
        next.save_messages();
        let (mut last, _rx) = next_run(next);
        last.load_messages(&bo());
        assert_eq!(last.timelines.get(&bo(), "a").unwrap().body, "changed");
    }

    #[tokio::test]
    async fn only_the_newest_are_kept() {
        let (_dir, mut s, _rx) = test_session();
        s.open_omemo();
        for i in 0..KEPT + RECENT + 1 {
            let message = Message::text(format!("m{i}"), "bo@example.org", "x", i as i64);
            s.timelines
                .apply(Parsed::own(bo(), false, message, Action::New));
        }
        s.save_messages();
        let (mut next, _rx) = next_run(s);
        next.load_messages(&bo());
        let kept = next.timelines.saved(&bo());
        assert_eq!(kept.len(), KEPT);
        assert_eq!(kept.last().unwrap().at, (KEPT + RECENT) as i64);
    }

    #[tokio::test]
    async fn rooms_keep_their_messages_until_left() {
        let (_dir, mut s, _rx) = test_session();
        s.open_omemo();
        let room = BareJid::new("club@conference.example.org").unwrap();
        s.rooms.insert(room.clone(), Room::new("alice".into()));
        s.save_rooms();
        receive(&mut s, &room, true, "a", now_ms());
        s.save_messages();

        let (mut next, rx) = next_run(s);
        let id = ConversationId(room.to_string());
        command(&mut next, ConversationCommand::OpenConversation(id.clone()))
            .await
            .unwrap();
        assert_eq!(shown(&rx).0, ["a"]);
        // Whether it takes unencrypted messages is not known yet.
        let say = MessageCommand::SendText {
            conversation: id.clone(),
            body: "hi".into(),
            reply_to: None,
            mentions: Vec::new(),
            thread: None,
        };
        assert!(command(&mut next, say).await.is_err());
        command(&mut next, ConversationCommand::LeaveConversation(id))
            .await
            .unwrap();
        next.save_messages();
        let (mut last, _rx) = next_run(next);
        last.load_messages(&room);
        assert!(last.timelines.saved(&room).is_empty());
    }
}
