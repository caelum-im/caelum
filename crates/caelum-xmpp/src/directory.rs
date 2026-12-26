// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Browsing a group chat service's public rooms (XEP-0045 §6.3): the
//! service's `disco#items`, a page at a time (Result Set Management,
//! XEP-0059), and each room's `disco#info` for its name, description and
//! how many people are in it.

use std::collections::HashMap;

use anyhow::Result;
use caelum_core::{ConversationId, RoomEvent, SpaceChild};
use tokio_xmpp::jid::{BareJid, Jid};
use tokio_xmpp::minidom::Element;
use tokio_xmpp::parsers::disco::{
    DiscoInfoQuery, DiscoInfoResult, DiscoItemsQuery, DiscoItemsResult,
};
use tokio_xmpp::parsers::rsm::SetQuery;
use tokio_xmpp::parsers::stanza_error::StanzaError;

use crate::{Session, reason};

/// Rooms asked for at a time.
const PAGE: usize = 30;
/// Items of a domain probed for a group chat service, at most.
const PROBED: usize = 10;
/// Pages read at most, one after another, looking for rooms a search
/// matches: the service only lists, so the search is done here.
const SEARCHED_PAGES: usize = 10;

#[derive(Default)]
pub struct DirectorySession {
    pub iqs: HashMap<String, DirectoryIq>,
    listing: Option<Listing>,
    /// Counts listings, so answers to one the user left are dropped.
    generation: u64,
}

/// The listing the UI shows.
struct Listing {
    generation: u64,
    /// The server as the user named it; `None` for the account's own.
    server: Option<String>,
    query: String,
    /// The group chat service whose rooms these are, once found.
    service: Option<BareJid>,
    rooms: Vec<SpaceChild>,
    /// The page being read, while its rooms' details come.
    page: Vec<SpaceChild>,
    waiting: usize,
    /// Where the next page starts, if there is one.
    after: Option<String>,
    /// Pages read for this search.
    pages: usize,
}

pub enum DirectoryIq {
    /// Whether what the user named is a group chat service.
    Service(u64, BareJid),
    /// The items of a domain, among which to look for its service.
    Candidates(u64),
    /// Whether one of those items is the service; the rest come next.
    Probe(u64, BareJid, Vec<BareJid>),
    /// A page of the service's rooms.
    Items(u64),
    /// One room's details.
    RoomInfo(u64, BareJid),
}

impl DirectoryIq {
    fn generation(&self) -> u64 {
        match self {
            Self::Service(g, _)
            | Self::Candidates(g)
            | Self::Probe(g, _, _)
            | Self::Items(g)
            | Self::RoomInfo(g, _) => *g,
        }
    }
}

/// Whether service discovery describes a group chat service.
fn is_service(info: &DiscoInfoResult) -> bool {
    info.identities
        .iter()
        .any(|i| i.category == "conference" && i.type_ == "text")
}

/// A room's name, description and occupant count from its `disco#info`.
fn room_details(room: &mut SpaceChild, info: &DiscoInfoResult) {
    if let Some(name) = info
        .identities
        .iter()
        .find(|i| i.category == "conference")
        .and_then(|i| i.name.clone())
        .filter(|n| !n.trim().is_empty())
    {
        room.name = name;
    }
    let field = |var: &str| {
        info.extensions
            .iter()
            .flat_map(|form| &form.fields)
            .find(|f| f.var.as_deref() == Some(var))
            .and_then(|f| f.values.first())
            .filter(|v| !v.trim().is_empty())
            .cloned()
    };
    room.topic = field("muc#roominfo_description").or_else(|| field("muc#roominfo_subject"));
    if let Some(count) = field("muc#roominfo_occupants").and_then(|n| n.parse().ok()) {
        room.members = count;
    }
}

/// Whether a room answers the user's search.
fn matches(room: &SpaceChild, query: &str) -> bool {
    let query = query.to_lowercase();
    query.is_empty()
        || room.name.to_lowercase().contains(&query)
        || room.id.0.to_lowercase().contains(&query)
        || room
            .topic
            .as_ref()
            .is_some_and(|t| t.to_lowercase().contains(&query))
}

impl Session {
    async fn send_directory_iq(
        &mut self,
        to: BareJid,
        payload: Element,
        kind: DirectoryIq,
    ) -> Result<()> {
        let id = self.next_id("directory");
        self.directory.iqs.insert(id.clone(), kind);
        self.send(crate::iq_get(id, Some(Jid::from(to)), payload).into())
            .await
    }

    /// Lists the public rooms of the account's group chat service, or of
    /// the server the user named, or the next page of them.
    pub(crate) async fn list_public_rooms(
        &mut self,
        server: Option<String>,
        query: String,
        more: bool,
    ) -> Result<()> {
        if more {
            let next = self
                .directory
                .listing
                .as_ref()
                .and_then(|l| Some((l.generation, l.service.clone()?, l.after.clone()?)));
            if let Some((generation, service, after)) = next {
                if let Some(listing) = self.directory.listing.as_mut() {
                    listing.pages = 0;
                }
                return self.request_rooms(generation, service, Some(after)).await;
            }
        }
        // A new search of the rooms already listed needs no new requests.
        if let Some(listing) = self.directory.listing.as_mut()
            && listing.server == server
            && listing.query != query
            && listing.waiting == 0
            && listing.service.is_some()
        {
            listing.query = query;
            listing.pages = 0;
            return self.page_read().await;
        }
        self.directory.generation += 1;
        let generation = self.directory.generation;
        self.directory.listing = Some(Listing {
            generation,
            server: server.clone(),
            query,
            service: None,
            rooms: Vec::new(),
            page: Vec::new(),
            waiting: 0,
            after: None,
            pages: 0,
        });
        match server {
            None => match self.muc.service.clone() {
                Some(service) => self.request_rooms(generation, service, None).await,
                None => {
                    self.directory_failed("Your server has no group chat service".into());
                    Ok(())
                }
            },
            Some(server) => match BareJid::new(server.trim()) {
                Ok(jid) => {
                    let query: Element = DiscoInfoQuery { node: None }.into();
                    self.send_directory_iq(
                        jid.clone(),
                        query,
                        DirectoryIq::Service(generation, jid),
                    )
                    .await
                }
                Err(_) => {
                    self.directory_failed(format!("{server} is not a server's address"));
                    Ok(())
                }
            },
        }
    }

    async fn request_rooms(
        &mut self,
        generation: u64,
        service: BareJid,
        after: Option<String>,
    ) -> Result<()> {
        if let Some(listing) = self.directory.listing.as_mut() {
            listing.service = Some(service.clone());
        }
        let query: Element = DiscoItemsQuery {
            node: None,
            rsm: Some(SetQuery {
                max: Some(PAGE),
                after,
                before: None,
                index: None,
            }),
        }
        .into();
        self.send_directory_iq(service, query, DirectoryIq::Items(generation))
            .await
    }

    fn directory_failed(&self, error: String) {
        let Some(listing) = &self.directory.listing else {
            return;
        };
        self.ctx.events.send(RoomEvent::PublicRooms {
            server: listing.server.clone(),
            query: listing.query.clone(),
            rooms: Vec::new(),
            more: false,
            error: Some(error),
        });
    }

    fn send_public_rooms(&self) {
        let Some(listing) = &self.directory.listing else {
            return;
        };
        let rooms = listing
            .rooms
            .iter()
            .filter(|r| matches(r, &listing.query))
            .cloned()
            .collect();
        self.ctx.events.send(RoomEvent::PublicRooms {
            server: listing.server.clone(),
            query: listing.query.clone(),
            rooms,
            more: listing.after.is_some(),
            error: None,
        });
    }

    pub(crate) async fn on_directory_iq(
        &mut self,
        kind: DirectoryIq,
        result: Result<Option<Element>, StanzaError>,
    ) -> Result<()> {
        let generation = kind.generation();
        if self.directory.listing.as_ref().map(|l| l.generation) != Some(generation) {
            return Ok(());
        }
        let info = |result: &Result<Option<Element>, StanzaError>| {
            result
                .as_ref()
                .ok()
                .cloned()
                .flatten()
                .and_then(|p| DiscoInfoResult::try_from(p).ok())
        };
        match kind {
            DirectoryIq::Service(_, jid) => {
                if info(&result).is_some_and(|i| is_service(&i)) {
                    return self.request_rooms(generation, jid, None).await;
                }
                // A domain: its service is among its items.
                let query: Element = DiscoItemsQuery {
                    node: None,
                    rsm: None,
                }
                .into();
                self.send_directory_iq(jid, query, DirectoryIq::Candidates(generation))
                    .await?;
            }
            DirectoryIq::Candidates(_) => {
                let candidates: Vec<BareJid> = result
                    .ok()
                    .flatten()
                    .and_then(|p| DiscoItemsResult::try_from(p).ok())
                    .map(|items| {
                        items
                            .items
                            .into_iter()
                            .map(|i| i.jid.to_bare())
                            .filter(|j| j.node().is_none())
                            .take(PROBED)
                            .collect()
                    })
                    .unwrap_or_default();
                self.probe_next(generation, candidates).await?;
            }
            DirectoryIq::Probe(_, jid, rest) => {
                if info(&result).is_some_and(|i| is_service(&i)) {
                    return self.request_rooms(generation, jid, None).await;
                }
                self.probe_next(generation, rest).await?;
            }
            DirectoryIq::Items(_) => {
                let items = match result {
                    Ok(Some(payload)) => DiscoItemsResult::try_from(payload).ok(),
                    Ok(None) => None,
                    Err(e) => {
                        self.directory_failed(reason(&e));
                        return Ok(());
                    }
                };
                let Some(items) = items else {
                    self.directory_failed("the service's answer was not understood".into());
                    return Ok(());
                };
                log::debug!(
                    "{}: {} items listed, paging {:?}",
                    self.ctx.account,
                    items.items.len(),
                    items.rsm
                );
                let rooms: Vec<(BareJid, Option<String>)> = items
                    .items
                    .into_iter()
                    .filter(|i| i.jid.node().is_some())
                    .map(|i| (i.jid.to_bare(), i.name))
                    .collect();
                // Servers without paging send everything at once.
                let after = items
                    .rsm
                    .filter(|_| rooms.len() >= PAGE)
                    .and_then(|set| set.last);
                let page: Vec<SpaceChild> = rooms
                    .iter()
                    .map(|(jid, name)| SpaceChild {
                        id: ConversationId(jid.to_string()),
                        name: name
                            .clone()
                            .filter(|n| !n.trim().is_empty())
                            .unwrap_or_else(|| jid.to_string()),
                        joined: self.rooms.get(jid).is_some_and(|r| r.joined),
                        ..Default::default()
                    })
                    .collect();
                if let Some(listing) = self.directory.listing.as_mut() {
                    listing.after = after;
                    listing.waiting = page.len();
                    listing.page = page;
                }
                if rooms.is_empty() {
                    self.page_read().await?;
                }
                for (jid, _) in rooms {
                    let query: Element = DiscoInfoQuery { node: None }.into();
                    self.send_directory_iq(
                        jid.clone(),
                        query,
                        DirectoryIq::RoomInfo(generation, jid),
                    )
                    .await?;
                }
            }
            DirectoryIq::RoomInfo(_, jid) => {
                let details = info(&result);
                let Some(listing) = self.directory.listing.as_mut() else {
                    return Ok(());
                };
                if let Some(details) = details
                    && let Some(room) = listing.page.iter_mut().find(|r| r.id.0 == jid.as_str())
                {
                    room_details(room, &details);
                }
                listing.waiting = listing.waiting.saturating_sub(1);
                if listing.waiting == 0 {
                    let page = std::mem::take(&mut listing.page);
                    listing.rooms.extend(page);
                    self.page_read().await?;
                }
            }
        }
        Ok(())
    }

    /// Once a page's rooms are known: shows them, or for a search that
    /// found too few yet, reads the next page first.
    async fn page_read(&mut self) -> Result<()> {
        let Some(listing) = self.directory.listing.as_mut() else {
            return Ok(());
        };
        listing.pages += 1;
        log::debug!(
            "{}: {} public rooms read in {} pages",
            self.ctx.account,
            listing.rooms.len(),
            listing.pages
        );
        let found = listing
            .rooms
            .iter()
            .filter(|r| matches(r, &listing.query))
            .count();
        if !listing.query.is_empty()
            && found < PAGE
            && listing.pages < SEARCHED_PAGES
            && let (Some(service), Some(after)) = (listing.service.clone(), listing.after.clone())
        {
            let generation = listing.generation;
            return self.request_rooms(generation, service, Some(after)).await;
        }
        self.send_public_rooms();
        Ok(())
    }

    async fn probe_next(&mut self, generation: u64, mut candidates: Vec<BareJid>) -> Result<()> {
        if candidates.is_empty() {
            let server = self
                .directory
                .listing
                .as_ref()
                .and_then(|l| l.server.clone())
                .unwrap_or_default();
            self.directory_failed(format!("{server} has no group chat service"));
            return Ok(());
        }
        let next = candidates.remove(0);
        let query: Element = DiscoInfoQuery { node: None }.into();
        self.send_directory_iq(
            next.clone(),
            query,
            DirectoryIq::Probe(generation, next, candidates),
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rooms_take_their_details_from_service_discovery() {
        let info: Element = "<query xmlns='http://jabber.org/protocol/disco#info'>\
            <identity category='conference' type='text' name='Book club'/>\
            <feature var='http://jabber.org/protocol/muc'/>\
            <x xmlns='jabber:x:data' type='result'>\
            <field var='FORM_TYPE' type='hidden'><value>http://jabber.org/protocol/muc#roominfo</value></field>\
            <field var='muc#roominfo_description'><value>Novels</value></field>\
            <field var='muc#roominfo_occupants'><value>4</value></field>\
            </x></query>"
            .parse()
            .unwrap();
        let info = DiscoInfoResult::try_from(info).unwrap();
        assert!(is_service(&info));
        let mut room = SpaceChild {
            id: ConversationId("books@conference.example.org".into()),
            name: "books@conference.example.org".into(),
            ..Default::default()
        };
        room_details(&mut room, &info);
        assert_eq!(room.name, "Book club");
        assert_eq!(room.topic.as_deref(), Some("Novels"));
        assert_eq!(room.members, 4);
        assert!(matches(&room, "novel"));
        assert!(matches(&room, "BOOK"));
        assert!(!matches(&room, "chess"));
    }
}
