// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Threads of replies (XEP-0201): the one the user reads, the list of a
//! conversation's, and what a message sent in one carries.
//!
//! An archive cannot be asked for the messages of one thread. So this device
//! keeps those it has seen (see `index`), and shows them with the ones that
//! are loaded; and to load more of a thread is to load more of the
//! conversation, until more of the thread turns up.
//!
//! Which threads the user follows, and what is new in them, stays on this
//! device, as no protocol extension has a place for it.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;

use anyhow::{Result, anyhow};
use caelum_core::{
    ConversationId, Message, MessageKind, NotifyLevel, ThreadEntry, ThreadSummary, TimelineEvent,
};
use tokio_xmpp::jid::BareJid;
use tokio_xmpp::minidom::Element;
use tokio_xmpp::minidom::rxml::xml_ncname;
use tokio_xmpp::parsers::message::Thread;

use crate::Session;
use crate::index::{Index, Kept};
use crate::parse::{NS_REPLY, Parsed, ReplyRef};

/// Pages of a conversation's history to look for more of a thread in, before
/// its first known message is taken to be its first.
const PAGES: u32 = 5;

pub(crate) struct ThreadSession {
    open: Option<OpenThread>,
    /// The conversation whose threads are listed.
    list: Option<BareJid>,
    /// The messages in threads this device has seen.
    pub(crate) index: Index,
    /// The threads the user chose to follow, or not to, by conversation and
    /// thread id.
    follows: BTreeMap<BareJid, BTreeMap<String, bool>>,
    /// How many messages came to each thread while its conversation was
    /// closed, until the thread is opened or the conversation closed again.
    unread: HashMap<BareJid, HashMap<String, u64>>,
    /// Conversations the user interface was told have such threads.
    told: std::collections::HashSet<BareJid>,
}

impl ThreadSession {
    pub(crate) fn new() -> Self {
        Self {
            open: None,
            list: None,
            index: Index::of_threads(),
            follows: BTreeMap::new(),
            unread: HashMap::new(),
            told: Default::default(),
        }
    }
}

/// The thread the user reads.
struct OpenThread {
    conversation: BareJid,
    /// The message it was opened with.
    root: String,
    /// The pages of history yet to look through for more of it, while that
    /// is under way.
    pages: Option<u32>,
    /// How many of its messages the user interface has.
    shown: usize,
    /// It changed since, while a page of history was coming in.
    stale: bool,
}

/// What a message sent in a thread says of it.
pub(crate) struct InThread {
    pub(crate) thread: Thread,
    /// The message to answer, for the first message of a new thread: this is
    /// how others know where the thread starts.
    pub(crate) answers: Option<String>,
}

impl Session {
    /// The id of the thread that message `id` is in, or starts, loaded or
    /// not.
    fn thread_id(&self, conversation: &BareJid, id: &str) -> Option<String> {
        self.timelines
            .thread_of(conversation, id)
            .or_else(|| self.threads.index.thread_of(conversation, id))
            .map(str::to_owned)
    }

    /// Reads what is kept of a conversation's threads, before its first
    /// messages show.
    pub(crate) fn read_kept_threads(&mut self, conversation: &BareJid) {
        let Some(omemo) = &self.e2e.omemo else { return };
        if self.timelines.has_starts(conversation) {
            return;
        }
        let starts = self.threads.index.threads(omemo, conversation);
        self.timelines.set_starts(conversation, starts);
    }

    /// The messages kept of a thread that are not loaded.
    fn kept_of_thread(&mut self, conversation: &BareJid, thread: &str) -> Vec<Kept> {
        let Some(omemo) = &self.e2e.omemo else {
            return Vec::new();
        };
        let mut kept = self.threads.index.thread(omemo, conversation, thread);
        kept.retain(|kept| {
            kept.ids
                .iter()
                .all(|id| self.timelines.get(conversation, id).is_none())
        });
        for kept in &mut kept {
            let sender = &kept.message.sender_id;
            kept.message.sender_avatar = match kept.message.own {
                true => self.avatar_of(&self.own),
                false => BareJid::new(sender).ok().and_then(|j| self.avatar_of(&j)),
            };
        }
        kept
    }

    /// All that is known of a thread, its first message first, and whether
    /// its start is known but not loaded.
    fn whole_thread(&mut self, conversation: &BareJid, thread: &str) -> (Vec<Message>, bool) {
        let kept = self.kept_of_thread(conversation, thread);
        let start_missing = kept.first().is_some_and(|kept| kept.starts);
        let mut loaded = self.timelines.messages_of_thread(conversation, thread);
        if kept.is_empty() {
            return (loaded, false);
        }
        // The first is where the thread starts, whenever its clock says it
        // was sent.
        let mut all = Vec::with_capacity(kept.len() + loaded.len());
        let starts_loaded = !start_missing
            && loaded
                .first()
                .is_some_and(|m| self.timelines.thread_starts_here(conversation, &m.id));
        let mut kept: Vec<Message> = kept.into_iter().map(|kept| kept.message).collect();
        if start_missing {
            all.push(kept.remove(0));
        } else if starts_loaded {
            all.push(loaded.remove(0));
        }
        let mut rest = kept;
        rest.append(&mut loaded);
        rest.sort_by_key(|m| m.timestamp_ms);
        all.append(&mut rest);
        // Only the first can start it.
        for message in all.iter_mut().skip(1) {
            message.thread = None;
        }
        (all, start_missing)
    }

    /// Every thread of a conversation known here, the one with the latest
    /// message first.
    fn all_threads(&mut self, conversation: &BareJid) -> Vec<ThreadEntry> {
        self.load_messages(conversation);
        let mut ids = self.timelines.thread_ids(conversation);
        if let Some(omemo) = &self.e2e.omemo {
            ids.extend(self.threads.index.threads(omemo, conversation).into_keys());
        }
        ids.sort();
        ids.dedup();
        let mut threads: Vec<(i64, ThreadEntry)> = ids
            .into_iter()
            .filter_map(|id| {
                let (messages, _) = self.whole_thread(conversation, &id);
                let (root, replies) = messages.split_first()?;
                let there = || replies.iter().filter(|m| m.kind != MessageKind::Redacted);
                let latest = there().next_back()?;
                let unread = self.threads.unread.get(conversation);
                let entry = ThreadEntry {
                    root: root.id.clone(),
                    sender: root.sender_name.clone(),
                    body: root.preview(),
                    summary: ThreadSummary {
                        replies: there().count() as u32,
                        latest: Some((latest.sender_name.clone(), latest.preview())),
                    },
                    unread: unread.and_then(|u| u.get(&id)).copied().unwrap_or(0),
                };
                Some((latest.timestamp_ms, entry))
            })
            .collect();
        threads.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
        threads.into_iter().map(|(_, entry)| entry).collect()
    }

    /// Counts a message that came while its conversation was closed as new
    /// in its thread.
    pub(crate) fn count_in_thread(&mut self, parsed: &Parsed) {
        let Some(thread) = &parsed.thread else { return };
        if parsed.message.own || self.open.contains(&parsed.conversation) {
            return;
        }
        *self
            .threads
            .unread
            .entry(parsed.conversation.clone())
            .or_default()
            .entry(thread.clone())
            .or_default() += 1;
    }

    /// The user has seen what was new in a conversation's threads.
    pub(crate) fn threads_read(&mut self, conversation: &BareJid) {
        if self.threads.unread.remove(conversation).is_some() {
            self.tell_unread_threads(conversation);
        }
    }

    /// Tells the user interface whether any of a conversation's threads has
    /// something new, if that changed.
    pub(crate) fn tell_unread_threads(&mut self, conversation: &BareJid) {
        // Messages may name a thread that does not count as one (yet).
        let any = self.threads.unread.get(conversation).is_some_and(|unread| {
            let counts = self.timelines.thread_ids(conversation);
            unread.keys().any(|thread| counts.contains(thread))
        });
        let changed = match any {
            true => self.threads.told.insert(conversation.clone()),
            false => self.threads.told.remove(conversation),
        };
        if changed {
            self.ctx.events.send(TimelineEvent::UnreadThreads {
                conversation: ConversationId(conversation.to_string()),
                any,
            });
        }
    }

    fn follows_path(&self) -> Option<PathBuf> {
        let dir = self.ctx.storage.account_dir(&self.ctx.account).ok()?;
        Some(dir.join("xmpp-threads-followed.json"))
    }

    pub(crate) fn load_follows(&mut self) {
        let saved: BTreeMap<String, BTreeMap<String, bool>> = self
            .follows_path()
            .and_then(|path| caelum_core::fs::read(path).ok())
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        self.threads.follows = saved
            .into_iter()
            .filter_map(|(jid, threads)| Some((BareJid::new(&jid).ok()?, threads)))
            .collect();
    }

    /// What the user chose for a thread, if anything.
    pub(crate) fn follows(&self, conversation: &BareJid, thread: &str) -> Option<bool> {
        self.threads.follows.get(conversation)?.get(thread).copied()
    }

    /// Whether the user has this thread in front of them.
    pub(crate) fn reads_thread(&self, conversation: &BareJid, thread: &str) -> bool {
        !self.in_background
            && self.threads.list.is_none()
            && self.threads.open.as_ref().is_some_and(|open| {
                open.conversation == *conversation
                    && self.thread_id(conversation, &open.root).as_deref() == Some(thread)
            })
    }

    /// Has the replies of the thread that `root` is in notify the user, or
    /// no longer.
    pub(crate) fn follow_thread(&mut self, conversation: BareJid, root: String, follow: bool) {
        // One without replies has no id yet.
        let Some(thread) = self.thread_id(&conversation, &root) else {
            return;
        };
        self.threads
            .follows
            .entry(conversation.clone())
            .or_default()
            .insert(thread, follow);
        let saved: BTreeMap<String, &BTreeMap<String, bool>> = self
            .threads
            .follows
            .iter()
            .map(|(jid, threads)| (jid.to_string(), threads))
            .collect();
        if let Some(path) = self.follows_path()
            && let Err(e) = serde_json::to_vec(&saved)
                .map_err(anyhow::Error::from)
                .and_then(|bytes| caelum_core::fs::write(path, bytes).map_err(Into::into))
        {
            log::error!("saving the threads followed: {e:#}");
        }
        self.tell_followed(&conversation, root);
    }

    /// Tells whether the replies of the thread `root` is in notify the user,
    /// where that can be changed.
    fn tell_followed(&self, conversation: &BareJid, root: String) {
        let Some(thread) = self.thread_id(conversation, &root) else {
            return;
        };
        let group = self.rooms.contains_key(conversation);
        let level = self.thread_level(conversation, group, Some(&thread));
        if level == NotifyLevel::Off {
            return;
        }
        self.ctx.events.send(TimelineEvent::ThreadFollowed {
            conversation: ConversationId(conversation.to_string()),
            root,
            followed: level == NotifyLevel::All,
        });
    }

    /// What to send with a message in the thread that `root` is in, or
    /// starts with this one.
    pub(crate) fn in_thread(&self, to: &BareJid, root: &str) -> Result<InThread> {
        if let Some(id) = self.thread_id(to, root) {
            return Ok(InThread {
                thread: Thread { parent: None, id },
                answers: None,
            });
        }
        let mut random = [0u8; 16];
        getrandom::fill(&mut random).map_err(|e| anyhow!("no random source: {e}"))?;
        let id: String = random.iter().map(|b| format!("{b:02x}")).collect();
        Ok(InThread {
            thread: Thread { parent: None, id },
            answers: Some(root.to_owned()),
        })
    }

    /// The element of a reply (XEP-0461) to message `original`, and what it
    /// says of it.
    pub(crate) fn reply_to(&self, to: &BareJid, original: &str) -> Result<(Element, ReplyRef)> {
        let id = self.reference(to, original)?;
        let quoted = self
            .timelines
            .get(to, original)
            .ok_or_else(|| anyhow!("that message is no longer loaded"))?;
        let element = Element::builder("reply", NS_REPLY)
            .attr(xml_ncname!("to").into(), quoted.sender_id.as_str())
            .attr(xml_ncname!("id").into(), id.as_str())
            .build();
        let quote = Some(quoted.preview());
        Ok((element, ReplyRef { id, quote }))
    }

    /// Has the user interface show new and changed messages of a
    /// conversation, and in its open thread.
    pub(crate) fn show_messages(&mut self, conversation: &BareJid, messages: Vec<Message>) {
        if messages.is_empty() {
            return;
        }
        let in_threads = messages
            .iter()
            .any(|m| m.thread.is_some() || m.in_thread.is_some());
        let paging = self.history.get(conversation).is_some_and(|h| h.in_flight);
        if let Some(open) = &self.threads.open
            && open.conversation == *conversation
        {
            let thread = self.thread_id(conversation, &open.root);
            let stale = messages.iter().any(|m| {
                m.id == open.root
                    || thread.is_some()
                        && self.timelines.thread_of(conversation, &m.id) == thread.as_deref()
            });
            if let Some(open) = &mut self.threads.open {
                open.stale |= stale;
            }
        }
        // Of those kept from before, the UI gets a change with the message.
        let mut messages = messages;
        messages.retain(|m| !self.timelines.is_hidden(conversation, &m.id));
        if !messages.is_empty() {
            self.ctx.events.send(TimelineEvent::MessagesUpserted {
                conversation: ConversationId(conversation.to_string()),
                messages,
            });
        }
        // A page of history may bring much of them: show it at its end.
        if !paging {
            self.show_open_thread(conversation);
            if in_threads {
                self.show_thread_list(conversation);
            }
        }
    }

    /// Shows the open thread again, if it is of this conversation and
    /// changed. Returns whether there is more of it than before.
    fn show_open_thread(&mut self, conversation: &BareJid) -> bool {
        let Some(open) = &mut self.threads.open else {
            return false;
        };
        if open.conversation != *conversation || !std::mem::take(&mut open.stale) {
            return false;
        }
        let (root, shown) = (open.root.clone(), open.shown);
        let messages = match self.thread_id(conversation, &root) {
            Some(thread) => self.whole_thread(conversation, &thread).0,
            None => self.timelines.thread(conversation, &root),
        };
        // One that is in no thread that is known, and not loaded.
        let messages = match messages.is_empty() {
            true => self.timelines.thread(conversation, &root),
            false => messages,
        };
        let now = messages.len();
        self.ctx.events.send(TimelineEvent::ThreadReset {
            conversation: ConversationId(conversation.to_string()),
            root: root.clone(),
            messages,
        });
        self.tell_followed(conversation, root);
        if let Some(open) = &mut self.threads.open {
            open.shown = now;
        }
        now > shown
    }

    fn show_thread_list(&mut self, conversation: &BareJid) {
        if self.threads.list.as_ref() != Some(conversation) {
            return;
        }
        let complete = self.history.get(conversation).is_some_and(|h| h.complete);
        let entries = self.all_threads(conversation);
        self.ctx.events.send(TimelineEvent::ThreadList {
            conversation: ConversationId(conversation.to_string()),
            entries,
            more: !complete,
            error: None,
        });
    }

    pub(crate) fn open_thread(&mut self, conversation: BareJid, root: String) {
        self.threads.open = Some(OpenThread {
            conversation: conversation.clone(),
            root,
            pages: None,
            shown: 0,
            stale: true,
        });
        self.read_kept_threads(&conversation);
        self.show_open_thread(&conversation);
        let root = self.threads.open.as_ref().map(|open| open.root.clone());
        if let Some(thread) = root.and_then(|root| self.thread_id(&conversation, &root))
            && let Some(unread) = self.threads.unread.get_mut(&conversation)
            && unread.remove(&thread).is_some()
        {
            self.tell_unread_threads(&conversation);
        }
    }

    /// Closes the open thread, if it is of this conversation.
    pub(crate) fn close_thread(&mut self, conversation: &BareJid) {
        self.threads
            .open
            .take_if(|open| open.conversation == *conversation);
    }

    pub(crate) async fn list_threads(&mut self, conversation: BareJid, more: bool) -> Result<()> {
        self.threads.list = Some(conversation.clone());
        let reachable = self.reachable(&conversation);
        let history = self.history.entry(conversation.clone()).or_default();
        // With the end of the page that is coming.
        if history.in_flight {
            return Ok(());
        }
        if more && !history.complete && reachable {
            return self.query_archive(conversation).await;
        }
        self.show_thread_list(&conversation);
        Ok(())
    }

    pub(crate) fn close_thread_list(&mut self, conversation: &BareJid) {
        self.threads.list.take_if(|listed| listed == conversation);
    }

    /// Looks for earlier messages of the open thread.
    pub(crate) async fn load_older_in_thread(&mut self, conversation: &BareJid) -> Result<()> {
        if let Some(open) = &mut self.threads.open
            && open.conversation == *conversation
        {
            open.pages = Some(PAGES);
            self.look_through_history(conversation, false).await?;
        }
        Ok(())
    }

    /// Loads another page of history if the user waits for more of the open
    /// thread, and the last page had none.
    async fn look_through_history(&mut self, conversation: &BareJid, found: bool) -> Result<()> {
        let Some(root) = self
            .threads
            .open
            .as_ref()
            .filter(|open| open.conversation == *conversation)
            .map(|open| open.root.clone())
        else {
            return Ok(());
        };
        // A start known from before is there to be found, however far back.
        let start_missing = match self.thread_id(conversation, &root) {
            Some(thread) => self.whole_thread(conversation, &thread).1,
            None => false,
        };
        let reachable = self.reachable(conversation);
        let Some(open) = &mut self.threads.open else {
            return Ok(());
        };
        let Some(pages) = open.pages else {
            return Ok(());
        };
        let history = self.history.entry(conversation.clone()).or_default();
        let start = history.complete
            || pages == 0 && !start_missing
            || self.timelines.thread_starts_here(conversation, &open.root);
        let found = found || pages == 0 || !reachable;
        let id = ConversationId(conversation.to_string());
        if start || found {
            open.pages = None;
            let root = open.root.clone();
            self.ctx.events.send(match start {
                true => TimelineEvent::ThreadExhausted {
                    conversation: id,
                    root,
                },
                false => TimelineEvent::HistoryPageFinished {
                    conversation: id,
                    thread: Some(root),
                    error: None,
                },
            });
        } else if !history.in_flight {
            open.pages = Some(pages - 1);
            self.query_archive(conversation.clone()).await?;
        }
        Ok(())
    }

    /// A page of a conversation's history came in, or none will.
    pub(crate) async fn page_finished(&mut self, conversation: &BareJid) -> Result<()> {
        let found = self.show_open_thread(conversation);
        self.show_thread_list(conversation);
        self.look_through_history(conversation, found).await
    }

    /// The pages asked for on a stream that is lost never come.
    pub(crate) fn forget_pages(&mut self) {
        self.mam_queries.clear();
        self.mam_iqs.clear();
        let waiting: Vec<BareJid> = self
            .history
            .iter_mut()
            .filter_map(|(jid, history)| {
                std::mem::take(&mut history.in_flight).then(|| jid.clone())
            })
            .collect();
        for jid in waiting {
            self.show_open_thread(&jid);
            let conversation = ConversationId(jid.to_string());
            let mut finished = vec![None];
            if let Some(open) = &mut self.threads.open
                && open.conversation == jid
                && open.pages.take().is_some()
            {
                finished.push(Some(open.root.clone()));
            }
            for thread in finished {
                self.ctx.events.send(TimelineEvent::HistoryPageFinished {
                    conversation: conversation.clone(),
                    thread,
                    error: None,
                });
            }
            self.show_thread_list(&jid);
        }
    }
}
