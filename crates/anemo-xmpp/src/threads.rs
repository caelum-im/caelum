//! Threads of replies (XEP-0201): the one the user reads, the list of a
//! conversation's, and what a message sent in one carries.
//!
//! A thread is known as far as the conversation's history is loaded: an
//! archive cannot be asked for the messages of one. So to load more of a
//! thread is to load more of the conversation, until more of the thread
//! turns up.

use anemo_core::{ConversationId, Message, TimelineEvent};
use anyhow::{Result, anyhow};
use tokio_xmpp::jid::BareJid;
use tokio_xmpp::minidom::Element;
use tokio_xmpp::minidom::rxml::xml_ncname;
use tokio_xmpp::parsers::message::Thread;

use crate::Session;
use crate::parse::{NS_REPLY, ReplyRef};

/// Pages of a conversation's history to look for more of a thread in, before
/// its first known message is taken to be its first.
const PAGES: u32 = 5;

#[derive(Default)]
pub(crate) struct ThreadSession {
    open: Option<OpenThread>,
    /// The conversation whose threads are listed.
    list: Option<BareJid>,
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
    /// What to send with a message in the thread that `root` is in, or
    /// starts with this one.
    pub(crate) fn in_thread(&self, to: &BareJid, root: &str) -> Result<InThread> {
        if let Some(id) = self.timelines.thread_of(to, root) {
            return Ok(InThread {
                thread: Thread {
                    parent: None,
                    id: id.to_owned(),
                },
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
        if let Some(open) = &mut self.threads.open
            && open.conversation == *conversation
        {
            let thread = self.timelines.thread_of(conversation, &open.root);
            open.stale |= messages.iter().any(|m| {
                m.id == open.root
                    || thread.is_some() && self.timelines.thread_of(conversation, &m.id) == thread
            });
        }
        self.ctx.events.send(TimelineEvent::MessagesUpserted {
            conversation: ConversationId(conversation.to_string()),
            messages,
        });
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
        let messages = self.timelines.thread(conversation, &open.root);
        let grew = messages.len() > open.shown;
        open.shown = messages.len();
        self.ctx.events.send(TimelineEvent::ThreadReset {
            conversation: ConversationId(conversation.to_string()),
            root: open.root.clone(),
            messages,
        });
        grew
    }

    fn show_thread_list(&self, conversation: &BareJid) {
        if self.threads.list.as_ref() != Some(conversation) {
            return;
        }
        let complete = self.history.get(conversation).is_some_and(|h| h.complete);
        self.ctx.events.send(TimelineEvent::ThreadList {
            conversation: ConversationId(conversation.to_string()),
            entries: self.timelines.threads(conversation),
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
        self.show_open_thread(&conversation);
    }

    /// Closes the open thread, if it is of this conversation.
    pub(crate) fn close_thread(&mut self, conversation: &BareJid) {
        self.threads
            .open
            .take_if(|open| open.conversation == *conversation);
    }

    pub(crate) async fn list_threads(&mut self, conversation: BareJid, more: bool) -> Result<()> {
        self.threads.list = Some(conversation.clone());
        let history = self.history.entry(conversation.clone()).or_default();
        // With the end of the page that is coming.
        if history.in_flight {
            return Ok(());
        }
        if more && !history.complete {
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
        let Some(open) = &mut self.threads.open else {
            return Ok(());
        };
        let Some(pages) = open.pages.filter(|_| open.conversation == *conversation) else {
            return Ok(());
        };
        let history = self.history.entry(conversation.clone()).or_default();
        let start = history.complete
            || pages == 0
            || self.timelines.thread_starts_here(conversation, &open.root);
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
