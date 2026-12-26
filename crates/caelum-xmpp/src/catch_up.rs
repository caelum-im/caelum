// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Catching up on the one-to-one chats of a time without a session, from
//! the account's archive (XEP-0313).
//!
//! A session bound with Bind 2 (XEP-0386) gets no offline messages: the
//! server drops them, as the archive has them too. Even without Bind 2, the
//! archive alone has what the user's other clients received and sent
//! meanwhile. A resumed stream (XEP-0198) can lack some of that as well:
//! ejabberd replays what came while the client was away, but loses the
//! carbons (XEP-0280) of what comes while the stream resumes, which takes it
//! about a second. So each new or resumed stream asks for all that came
//! after the last message seen here, whose archive id is kept with the
//! account. Until one is known, Bind 2 is not used, and offline messages
//! come as ever.
//!
//! What the user read elsewhere (XEP-0490), or answered, does not count as
//! unread. Group chats have archives of their own and are not part of this.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::Result;
use caelum_core::{AccountId, Storage};
use tokio_xmpp::jid::BareJid;
use tokio_xmpp::minidom::Element;
use tokio_xmpp::parsers::data_forms::{DataForm, DataFormType};
use tokio_xmpp::parsers::iq::Iq;
use tokio_xmpp::parsers::message::{Message as XmppMessage, MessageType};
use tokio_xmpp::parsers::rsm::SetQuery;
use tokio_xmpp::parsers::stanza_error::{DefinedCondition, StanzaError};
use tokio_xmpp::parsers::stanza_id::StanzaId;
use tokio_xmpp::parsers::{mam, ns};

use crate::parse::{Envelope, Unwrapped};
use crate::{Session, pm};

/// Messages to ask for at once.
const PAGE: usize = 100;
/// Messages to collect before showing them, if there are that many.
const ROUND: usize = 2000;

/// How far the account's archive is known, and the query for the rest.
#[derive(Default)]
pub struct CatchUp {
    /// The archive id of the last message seen; empty if the archive was
    /// empty when first looked at, and `None` before that.
    seen: Option<String>,
    unsaved: bool,
    /// Whether the next stream may use Bind 2: once `seen` is known.
    bind: Arc<AtomicBool>,
    /// The stream is new or resumed, and what was missed not asked for yet.
    due: bool,
    query: Option<Query>,
    /// What the query found so far, by archive id.
    found: Vec<(String, Unwrapped)>,
    /// The last message that came live during the query, which `seen` must
    /// not skip to before the rest is there.
    newer: Option<String>,
}

struct Query {
    /// The id of both the IQ and the query.
    id: String,
    kind: Kind,
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    /// What came after the last message seen.
    Missed,
    /// The newest messages, as the last seen is unknown to the archive.
    Newest,
    /// The very last message, as none was seen yet.
    Last,
}

fn path(storage: &Storage, account: &AccountId) -> Option<PathBuf> {
    storage
        .account_dir(account)
        .ok()
        .map(|d| d.join("xmpp-archive-seen"))
}

impl CatchUp {
    pub fn load(storage: &Storage, account: &AccountId) -> Self {
        let seen = path(storage, account)
            .and_then(|path| caelum_core::fs::read(path).ok())
            .and_then(|bytes| String::from_utf8(bytes).ok());
        let catch_up = Self::default();
        catch_up.bind.store(seen.is_some(), Ordering::Release);
        Self { seen, ..catch_up }
    }

    /// Whether streams may use Bind 2, which can change with each.
    pub fn may_bind(&self) -> Arc<AtomicBool> {
        self.bind.clone()
    }

    fn set_seen(&mut self, seen: Option<String>) {
        if self.seen != seen {
            self.bind.store(seen.is_some(), Ordering::Release);
            self.seen = seen;
            self.unsaved = true;
        }
    }

    /// A stream started or resumed: what came before it is due.
    pub fn stream_started(&mut self) {
        self.due = true;
        self.query = None;
        self.found.clear();
        self.newer = None;
    }

    pub fn is_query(&self, id: &str) -> bool {
        self.query.as_ref().is_some_and(|q| q.id == id)
    }

    /// A message the query found.
    pub fn found(&mut self, id: String, message: Unwrapped) {
        self.found.push((id, message));
    }

    /// Forgets the last message that came live if the query found it too:
    /// what it found after that one is newer still.
    fn compare_newer(&mut self) {
        if let Some(newer) = &self.newer
            && self.found.iter().any(|(id, _)| id == newer)
        {
            self.newer = None;
        }
    }

    /// Notes a message that came by itself, by the id the account's archive
    /// gave it.
    pub fn came(&mut self, message: &XmppMessage, own: &BareJid) {
        let Some(id) = archive_id(message, own) else {
            return;
        };
        let catching_up = self.due || self.query.is_some();
        match self.seen {
            Some(_) if catching_up => self.newer = Some(id),
            // Also the first one ever, as nothing before it is asked for.
            _ => self.set_seen(Some(id)),
        }
    }
}

/// The id `own`'s archive keeps a message under.
fn archive_id(message: &XmppMessage, own: &BareJid) -> Option<String> {
    message
        .payloads
        .iter()
        .filter(|p| p.is("stanza-id", ns::SID))
        .filter_map(|p| StanzaId::try_from(p.clone()).ok())
        .find(|s| s.by == *own)
        .map(|s| s.id)
}

/// Which messages the user has dealt with, going by `conversation` and
/// whether `is_mark` says so of a message: all up to the last mark in each
/// conversation.
fn read<T>(
    found: &[T],
    conversation: impl Fn(&T) -> Option<BareJid>,
    is_mark: impl Fn(&BareJid, &T) -> bool,
) -> Vec<bool> {
    let mut marked: HashMap<BareJid, bool> = HashMap::new();
    let mut read: Vec<bool> = found
        .iter()
        .rev()
        .map(|message| {
            let Some(conversation) = conversation(message) else {
                return true;
            };
            let mark = is_mark(&conversation, message);
            let marked = marked.entry(conversation).or_default();
            *marked |= mark;
            *marked
        })
        .collect();
    read.reverse();
    read
}

impl Session {
    /// Asks for what was missed, if the stream is new or resumed.
    pub(crate) async fn catch_up(&mut self) -> Result<()> {
        if !std::mem::take(&mut self.catch_up.due) {
            return Ok(());
        }
        match self.catch_up.seen {
            Some(_) => self.query_missed(Kind::Missed, None).await,
            None => self.query_missed(Kind::Last, None).await,
        }
    }

    /// Asks for a page, after the message `after` or the last seen.
    async fn query_missed(&mut self, kind: Kind, after: Option<String>) -> Result<()> {
        let id = self.next_id("missed");
        let missed = kind == Kind::Missed;
        let after = after.or_else(|| self.catch_up.seen.clone());
        let query = mam::Query {
            queryid: Some(mam::QueryId(id.clone())),
            node: None,
            form: Some(DataForm::new(DataFormType::Submit, ns::MAM, vec![])),
            set: Some(SetQuery {
                max: Some(if kind == Kind::Last { 1 } else { PAGE }),
                after: after.filter(|after| missed && !after.is_empty()),
                before: (!missed).then(String::new),
                index: None,
            }),
            flip_page: false,
        };
        self.catch_up.query = Some(Query {
            id: id.clone(),
            kind,
        });
        self.send(Iq::from_set(id, query).into()).await
    }

    /// The page asked for is complete.
    pub(crate) async fn on_missed(
        &mut self,
        result: Result<Option<Element>, StanzaError>,
    ) -> Result<()> {
        let Some(Query { kind, .. }) = self.catch_up.query.take() else {
            return Ok(());
        };
        let fin = match result {
            Ok(payload) => payload.and_then(|p| mam::Fin::try_from(p).ok()),
            Err(error)
                if kind == Kind::Missed
                    && error.defined_condition == DefinedCondition::ItemNotFound =>
            {
                log::info!("the archive no longer has the last message seen");
                self.catch_up.found.clear();
                return self.query_missed(Kind::Newest, None).await;
            }
            Err(error) => {
                // Offline messages are all there is without an archive.
                log::info!("the account has no archive: {:?}", error.defined_condition);
                self.catch_up.found.clear();
                self.catch_up.set_seen(None);
                return Ok(());
            }
        };
        self.catch_up.compare_newer();
        let last = self.catch_up.found.last().map(|(id, _)| id.clone());
        let complete = kind != Kind::Missed || last.is_none() || fin.is_none_or(|f| f.complete);
        if !complete && self.catch_up.found.len() < ROUND {
            return self.query_missed(kind, last).await;
        }
        let found = std::mem::take(&mut self.catch_up.found);
        if kind == Kind::Last {
            if self.catch_up.seen.is_none() {
                self.catch_up.set_seen(Some(last.unwrap_or_default()));
            }
            return Ok(());
        }
        self.show_missed(found, kind == Kind::Missed).await?;
        let last = last.or_else(|| self.catch_up.seen.clone());
        self.catch_up.set_seen(Some(last.unwrap_or_default()));
        if !complete {
            return self.query_missed(kind, None).await;
        }
        if let Some(newer) = self.catch_up.newer.take() {
            self.catch_up.set_seen(Some(newer));
        }
        Ok(())
    }

    /// Shows messages from the archive as if they came now. `new` if it is
    /// certain that they were not here before.
    async fn show_missed(&mut self, found: Vec<(String, Unwrapped)>, new: bool) -> Result<()> {
        let handled = read(
            &found,
            |(_, u)| self.missed_in(&u.message),
            |conversation, (id, u)| {
                let from_user = u
                    .message
                    .from
                    .as_ref()
                    .is_none_or(|f| f.to_bare() == self.own);
                let receipt = u.message.payloads.iter().any(|p| p.ns() == ns::RECEIPTS)
                    && u.message.bodies.is_empty();
                from_user && !receipt || self.mds.read_up_to(conversation) == Some(id)
            },
        );
        // Without a mark, messages that may have been here before say
        // nothing about being unread.
        for ((_, unwrapped), handled) in found.into_iter().zip(handled) {
            if unwrapped.message.type_ == MessageType::Groupchat {
                continue;
            }
            debug_assert!(matches!(unwrapped.envelope, Envelope::Archive { .. }));
            let unread = new && !handled;
            if unread {
                match self.on_invitation(&unwrapped.message).await {
                    Ok(false) => {}
                    Ok(true) => continue,
                    Err(e) => {
                        self.save_omemo_history();
                        return Err(e);
                    }
                }
            }
            if let Err(e) = self.on_unwrapped(unwrapped, Some(unread)).await {
                log::warn!("a message from the archive: {e:#}");
            }
        }
        self.save_omemo_history();
        Ok(())
    }

    /// The conversation a message in the account's archive belongs to.
    fn missed_in(&self, message: &XmppMessage) -> Option<BareJid> {
        let from = message.from.as_ref();
        let other = match from.filter(|f| f.to_bare() != self.own) {
            Some(from) => from,
            None => message.to.as_ref()?,
        };
        let bare = other.to_bare();
        match other.try_as_full() {
            Ok(occupant) if self.rooms.contains_key(&bare) => pm::key(occupant),
            _ => Some(bare),
        }
    }

    /// Keeps how far the archive was seen for the next run.
    pub(crate) fn save_seen(&mut self) {
        if !std::mem::take(&mut self.catch_up.unsaved) || !self.ever_online {
            return;
        }
        let Some(path) = path(&self.ctx.storage, &self.ctx.account) else {
            return;
        };
        let result = match &self.catch_up.seen {
            Some(seen) => caelum_core::fs::write(path, seen.clone().into_bytes()),
            None => caelum_core::fs::remove_file(path),
        };
        if let Err(e) = result {
            log::warn!("saving how far the archive was seen: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_the_user_read_or_answered_is_not_unread() {
        // (conversation, whether the message marks it as read)
        let found = [
            ("bob@example.org", false),
            ("carol@example.org", false),
            ("bob@example.org", true),
            ("bob@example.org", false),
        ];
        let read = read(
            &found,
            |(jid, _)| BareJid::new(jid).ok(),
            |_, (_, mark)| *mark,
        );
        assert_eq!(read, [true, false, true, false]);
    }

    #[test]
    fn only_the_accounts_own_archive_counts() {
        let message = |by: &str| {
            XmppMessage::chat(None).with_payload(StanzaId {
                id: "7".into(),
                by: by.parse().unwrap(),
            })
        };
        let own = BareJid::new("juliet@example.org").unwrap();
        let mut catch_up = CatchUp {
            seen: Some("5".into()),
            ..Default::default()
        };
        catch_up.came(&message("garden@conference.example.org"), &own);
        assert_eq!(catch_up.seen.as_deref(), Some("5"));
        catch_up.came(&message(own.as_str()), &own);
        assert_eq!(catch_up.seen.as_deref(), Some("7"));

        // The first message ever counts, while others are asked for or not.
        let mut first = CatchUp::default();
        first.stream_started();
        first.came(&message(own.as_str()), &own);
        assert_eq!(first.seen.as_deref(), Some("7"));

        // While earlier messages are on their way, one that is newer must
        // not make them count as seen.
        catch_up.stream_started();
        catch_up.seen = Some("5".into());
        catch_up.came(&message(own.as_str()), &own);
        assert_eq!(catch_up.seen.as_deref(), Some("5"));
        assert_eq!(catch_up.newer.as_deref(), Some("7"));

        // Nor may it take back what was found after it.
        let found = |id: &str| {
            let message = message(own.as_str());
            (id.to_owned(), crate::parse::unwrap(message, &own))
        };
        catch_up.found = vec![found("6")];
        catch_up.compare_newer();
        assert_eq!(catch_up.newer.as_deref(), Some("7"));
        catch_up.found = vec![found("6"), found("7"), found("8")];
        catch_up.compare_newer();
        assert_eq!(catch_up.newer, None);
    }
}
