// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Searching a conversation: the messages seen this session, the encrypted
//! ones this device has read (see `index`), and the server's archive where
//! it searches text: Full Text Search in MAM (XEP-0431), or the `withtext`
//! field ejabberd offers.

use std::collections::HashMap;

use anyhow::Result;
use caelum_core::{ConversationId, Message, TimelineEvent};
use tokio_xmpp::jid::{BareJid, Jid};
use tokio_xmpp::minidom::Element;
use tokio_xmpp::parsers::data_forms::{DataForm, DataFormType, Field};
use tokio_xmpp::parsers::iq::Iq;
use tokio_xmpp::parsers::mam;
use tokio_xmpp::parsers::ns;
use tokio_xmpp::parsers::rsm::SetQuery;
use tokio_xmpp::parsers::stanza_error::StanzaError;

use crate::Session;
use crate::index::{Change, Index};
use crate::parse::{self, Action, Envelope, ParseContext, Parsed, Unwrapped};

/// The archive form field of Full Text Search in MAM (XEP-0431).
pub const FULLTEXT_FIELD: &str = "{urn:xmpp:fulltext:0}fulltext";
/// ejabberd's own text search field.
pub const WITHTEXT_FIELD: &str = "withtext";
/// The most archived results a search asks for.
const SEARCH_PAGE: usize = 50;

/// A search in progress.
pub struct Search {
    conversation: BareJid,
    query: String,
    /// The matches among the messages seen this session, and the encrypted
    /// ones read before.
    loaded: Vec<Message>,
    /// Encrypted messages may be missing: those not read here since the
    /// index is kept.
    encrypted: bool,
    /// The matches from the archive.
    archived: Vec<Message>,
}

pub enum SearchIq {
    /// Asks the archive which fields it searches by.
    Form { archive: BareJid, search: Search },
    /// The end of the archive's results, for the query with this id.
    Query(String),
}

#[derive(Default)]
pub struct SearchSession {
    /// The text field each archive searches with, `None` if it has none.
    fields: HashMap<BareJid, Option<String>>,
    pub iqs: HashMap<String, SearchIq>,
    /// Searches waiting for archive results, by query id, with the
    /// archive that must send them.
    queries: HashMap<String, (BareJid, Search)>,
    /// The encrypted messages read on this device.
    pub index: Index,
}

impl SearchSession {
    pub fn is_search(&self, query_id: &str) -> bool {
        self.queries.contains_key(query_id)
    }
}

/// The text field an archive's form offers, if any.
pub fn text_field(form: &DataForm) -> Option<String> {
    let has = |var: &str| form.fields.iter().any(|f| f.var.as_deref() == Some(var));
    [FULLTEXT_FIELD, WITHTEXT_FIELD]
        .into_iter()
        .find(|var| has(var))
        .map(str::to_owned)
}

impl Session {
    /// Answers `Search`.
    pub(crate) async fn search(&mut self, conversation: BareJid, query: String) -> Result<()> {
        self.load_messages(&conversation);
        let mut loaded = self.timelines.search(&conversation, &query);
        let mut encrypted = self.encryption_enabled(&conversation);
        if let Some(omemo) = &self.e2e.omemo {
            let mut read = self.search.index.search(omemo, &conversation, &query);
            // What is loaded is as it shows now.
            read.retain(|m| self.timelines.get(&conversation, &m.id).is_none());
            for message in &mut read {
                message.sender_avatar = BareJid::new(&message.sender_id)
                    .ok()
                    .and_then(|sender| self.avatar_of(&sender));
            }
            encrypted |= !read.is_empty();
            loaded.extend(read);
        }
        let archive = if self.rooms.contains_key(&conversation) {
            conversation.clone()
        } else {
            self.own.clone()
        };
        let search = Search {
            conversation,
            query,
            loaded,
            encrypted,
            archived: Vec::new(),
        };
        match self.search.fields.get(&archive).cloned() {
            Some(Some(field)) => self.query_archive_text(archive, field, search).await,
            Some(None) => {
                self.finish_search(search, None);
                Ok(())
            }
            None => {
                let id = self.next_id("search-form");
                let mut iq = Iq::from_get(
                    id.clone(),
                    mam::Query {
                        queryid: None,
                        node: None,
                        form: None,
                        set: None,
                        flip_page: false,
                    },
                );
                if archive != self.own {
                    iq = iq.with_to(Jid::from(archive.clone()));
                }
                self.search
                    .iqs
                    .insert(id.clone(), SearchIq::Form { archive, search });
                if let Err(e) = self.send(iq.into()).await
                    && let Some(SearchIq::Form { search, .. }) = self.search.iqs.remove(&id)
                {
                    self.finish_search(search, Some(format!("{e:#}")));
                }
                Ok(())
            }
        }
    }

    async fn query_archive_text(
        &mut self,
        archive: BareJid,
        field: String,
        search: Search,
    ) -> Result<()> {
        let query_id = self.next_id("search-q");
        let iq_id = self.next_id("search");
        let mut fields = vec![Field::text_single(&field, &search.query)];
        if archive != search.conversation {
            fields.push(Field::text_single("with", search.conversation.as_str()));
        }
        let query = mam::Query {
            queryid: Some(mam::QueryId(query_id.clone())),
            node: None,
            form: Some(DataForm::new(DataFormType::Submit, ns::MAM, fields)),
            // The newest page.
            set: Some(SetQuery {
                max: Some(SEARCH_PAGE),
                after: None,
                before: Some(String::new()),
                index: None,
            }),
            flip_page: false,
        };
        let mut iq = Iq::from_set(iq_id.clone(), query);
        if archive != self.own {
            iq = iq.with_to(Jid::from(archive.clone()));
        }
        self.search
            .queries
            .insert(query_id.clone(), (archive, search));
        self.search
            .iqs
            .insert(iq_id, SearchIq::Query(query_id.clone()));
        if let Err(e) = self.send(iq.into()).await
            && let Some((_, search)) = self.search.queries.remove(&query_id)
        {
            self.finish_search(search, Some(format!("{e:#}")));
        }
        Ok(())
    }

    /// Keeps encrypted messages as they show now, to be searched, and those
    /// in threads.
    pub(crate) fn index_messages(&mut self, conversation: &BareJid, messages: &[Message]) {
        let Some(omemo) = &self.e2e.omemo else { return };
        for message in messages {
            let known = self.timelines.known(conversation, &message.id);
            self.search.index.keep(omemo, conversation, message, known);
            if let Some(thread) = self.timelines.place_in_thread(conversation, &message.id) {
                let known = self.timelines.known(conversation, &message.id);
                self.threads
                    .index
                    .keep_in_thread(omemo, conversation, message, known, thread);
            }
        }
    }

    /// Lets a correction or a deletion change a message that is kept, to be
    /// searched or in a thread, but not loaded, as the timeline only waits for it.
    pub(crate) fn index_change(&mut self, parsed: &Parsed) {
        let Some(omemo) = &self.e2e.omemo else { return };
        let (target, change) = match &parsed.action {
            Action::Correction { target } => (target, Change::Correct(&parsed.message)),
            Action::Retraction { target } => (target, Change::Delete),
            Action::Moderation { target } => (target, Change::Moderate),
            Action::New
            | Action::Reactions { .. }
            | Action::Source { .. }
            | Action::Call { .. } => return,
        };
        if self.timelines.get(&parsed.conversation, target).is_none() {
            for index in [&mut self.search.index, &mut self.threads.index] {
                index.change(
                    omemo,
                    &parsed.conversation,
                    target,
                    &parsed.message.sender_id,
                    parsed.occupant_id.as_deref(),
                    change,
                );
            }
        }
    }

    /// An archived message a search found.
    pub(crate) fn on_search_result(&mut self, unwrapped: Unwrapped) {
        let Envelope::Archive {
            query_id: Some(query_id),
            archive,
            ..
        } = &unwrapped.envelope
        else {
            return;
        };
        let Some((expected, _)) = self.search.queries.get(query_id) else {
            return;
        };
        if expected != archive {
            return;
        }
        let query_id = query_id.clone();
        // Encrypted messages: the server cannot have matched their text,
        // and decrypting one again would spend its key.
        if unwrapped
            .message
            .payloads
            .iter()
            .any(|p| p.name() == "encrypted")
        {
            return;
        }
        let rooms = &self.rooms;
        let roster = &self.roster;
        let room_nick = |jid: &BareJid| rooms.get(jid).map(|r| r.nick.clone());
        let contact_name = |jid: &BareJid| roster.get(jid).map(|c| c.name.clone());
        let cx = ParseContext {
            own: &self.own,
            room_nick: &room_nick,
            contact_name: &contact_name,
        };
        let Some(parsed) = parse::parse(unwrapped, &cx) else {
            return;
        };
        let Some((_, search)) = self.search.queries.get_mut(&query_id) else {
            return;
        };
        if parsed.action == Action::New
            && parsed.conversation == search.conversation
            && !parsed.message.body.is_empty()
        {
            search.archived.push(parsed.message);
        }
    }

    pub(crate) async fn on_search_iq(
        &mut self,
        kind: SearchIq,
        result: Result<Option<Element>, StanzaError>,
    ) -> Result<()> {
        match kind {
            SearchIq::Form { archive, search } => {
                let field = result
                    .ok()
                    .flatten()
                    .and_then(|p| mam::Query::try_from(p).ok())
                    .and_then(|q| q.form)
                    .and_then(|form| text_field(&form));
                self.search.fields.insert(archive.clone(), field.clone());
                match field {
                    Some(field) => self.query_archive_text(archive, field, search).await?,
                    None => self.finish_search(search, None),
                }
            }
            SearchIq::Query(query_id) => {
                let Some((_, search)) = self.search.queries.remove(&query_id) else {
                    return Ok(());
                };
                let error = result.err().map(|e| {
                    e.texts
                        .values()
                        .next()
                        .cloned()
                        .unwrap_or_else(|| format!("{:?}", e.defined_condition))
                });
                self.finish_search(search, error);
            }
        }
        Ok(())
    }

    fn finish_search(&self, search: Search, error: Option<String>) {
        if let Some(error) = &error {
            log::info!("archive search in {} failed: {error}", search.conversation);
        }
        let archive = if self.rooms.contains_key(&search.conversation) {
            search.conversation.clone()
        } else {
            self.own.clone()
        };
        let searched_archive = matches!(self.search.fields.get(&archive), Some(Some(_)));
        let note = if search.encrypted {
            Some(
                "Encrypted messages are searched on this device: those it has read or loaded \
                 so far."
                    .to_owned(),
            )
        } else if !searched_archive || error.is_some() {
            Some(
                "The server does not search its archive: only the messages loaded so far were \
                 searched."
                    .to_owned(),
            )
        } else {
            None
        };
        // What this session holds shows corrections, which the archive's
        // copy lacks.
        let mut messages = search.loaded;
        for message in search.archived {
            if !messages.iter().any(|m| m.id == message.id) {
                messages.push(message);
            }
        }
        messages.sort_by_key(|m| std::cmp::Reverse(m.timestamp_ms));
        self.ctx.events.send(TimelineEvent::SearchResults {
            conversation: ConversationId(search.conversation.to_string()),
            query: search.query,
            messages,
            note,
            // A failed archive search still has the loaded matches, which
            // the note explains.
            error: None,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_standard_text_field_wins() {
        let form = |vars: &[&str]| {
            DataForm::new(
                DataFormType::Form,
                ns::MAM,
                vars.iter().map(|v| Field::text_single(v, "")).collect(),
            )
        };
        assert_eq!(text_field(&form(&["with", "start"])), None);
        assert_eq!(
            text_field(&form(&["with", WITHTEXT_FIELD, FULLTEXT_FIELD])).as_deref(),
            Some(FULLTEXT_FIELD)
        );
        assert_eq!(
            text_field(&form(&["with", WITHTEXT_FIELD])).as_deref(),
            Some(WITHTEXT_FIELD)
        );
    }
}
