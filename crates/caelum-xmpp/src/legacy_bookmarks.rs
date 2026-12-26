// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Bookmarks of older clients (XEP-0048): one list of rooms, kept in a PEP
//! node or, before that, in private XML storage (XEP-0049). Many servers
//! turn them into those Vireo keeps (XEP-0402); for the others Vireo reads
//! the lists once for each account, and joins the rooms they join at
//! sign-in. Reading them only once keeps rooms the user leaves later from
//! coming back.
//!
//! On those servers Vireo also writes both lists, so that older clients
//! join and leave the rooms it does: every room once for each account, then
//! what changes here. A room an older client leaves is thus not added
//! again. Whatever else the lists hold stays as it is.

use std::collections::BTreeSet;
use std::path::PathBuf;

use anyhow::Result;
use tokio_xmpp::jid::BareJid;
use tokio_xmpp::minidom::Element;
use tokio_xmpp::minidom::rxml::xml_ncname;
use tokio_xmpp::parsers::iq::Iq;
use tokio_xmpp::parsers::stanza_error::{DefinedCondition, StanzaError};

use crate::muc::{MucIq, Room};
use crate::{Session, pep};

/// The namespace of the list, and the PEP node with it.
const NS_LEGACY: &str = "storage:bookmarks";
const NS_PRIVATE: &str = "jabber:iq:private";

#[derive(Clone, Debug, PartialEq)]
struct LegacyBookmark {
    room: BareJid,
    name: Option<String>,
    nick: Option<String>,
    password: Option<String>,
}

/// The rooms to join in an answer, wherever in it the list is.
fn parse(payload: &Element) -> Vec<LegacyBookmark> {
    if !payload.is("storage", NS_LEGACY) {
        return payload.children().flat_map(parse).collect();
    }
    payload
        .children()
        .filter(|c| c.name() == "conference")
        .filter(|c| matches!(c.attr("autojoin"), Some("1" | "true")))
        .filter_map(|c| {
            let text = |name: &str| {
                c.children()
                    .find(|child| child.name() == name)
                    .map(|child| child.text())
                    .filter(|text| !text.trim().is_empty())
            };
            Some(LegacyBookmark {
                room: BareJid::new(c.attr("jid")?)
                    .ok()
                    .filter(|jid| jid.node().is_some())?,
                name: c
                    .attr("name")
                    .filter(|n| !n.trim().is_empty())
                    .map(str::to_owned),
                nick: text("nick"),
                password: text("password"),
            })
        })
        .collect()
}

/// Where a list is kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// The PEP node.
    Pep,
    /// Private XML storage.
    Private,
}

/// Rooms whose place in the lists changed.
#[derive(Default)]
pub struct LegacyChanges {
    waiting: BTreeSet<BareJid>,
    /// Those being written, to both lists.
    writing: BTreeSet<BareJid>,
    /// How many lists are being written.
    lists: u8,
    /// Whether every room is among those being written.
    all: bool,
}

impl LegacyChanges {
    /// What was being written may not have arrived.
    pub fn stream_started(&mut self) {
        self.waiting.append(&mut self.writing);
        self.lists = 0;
        self.all = false;
    }
}

/// Whether a server with these features keeps the lists and the bookmarks
/// Vireo publishes the same (XEP-0402 §5, XEP-0411).
pub fn converted(features: &BTreeSet<String>) -> bool {
    [
        "urn:xmpp:bookmarks:1#compat",
        "urn:xmpp:bookmarks:1#compat-pep",
        "urn:xmpp:bookmarks-conversion:0",
    ]
    .iter()
    .any(|feature| features.contains(*feature))
}

/// The list in an answer, wherever in it that is.
fn storage(payload: &Element) -> Option<&Element> {
    if payload.is("storage", NS_LEGACY) {
        return Some(payload);
    }
    payload.children().find_map(storage)
}

fn is_for(conference: &Element, room: &BareJid) -> bool {
    conference.name() == "conference"
        && conference
            .attr("jid")
            .and_then(|jid| BareJid::new(jid).ok())
            .is_some_and(|jid| jid == *room)
}

/// Makes `list` say what `room` is now, joined or left (`None`), and
/// whether that changed anything. What Vireo does not know stays, in the
/// room's entry too.
fn write(list: &mut Element, jid: &BareJid, room: Option<&Room>) -> bool {
    let entry = list.children().find(|c| is_for(c, jid)).cloned();
    let Some(room) = room else {
        if entry.is_none() {
            return false;
        }
        let kept: Vec<Element> = list
            .children()
            .filter(|c| !is_for(c, jid))
            .cloned()
            .collect();
        *list = Element::builder("storage", NS_LEGACY)
            .append_all(kept)
            .build();
        return true;
    };
    let wanted = LegacyBookmark {
        room: jid.clone(),
        name: room.name.clone(),
        nick: Some(room.nick.clone()),
        password: room.password.clone(),
    };
    let mut entry = entry.unwrap_or_else(|| Element::builder("conference", NS_LEGACY).build());
    let current = parse(
        &Element::builder("storage", NS_LEGACY)
            .append(entry.clone())
            .build(),
    );
    if current.first().is_some_and(|current| {
        // A room without a name keeps the one another client gave it.
        LegacyBookmark {
            name: wanted.name.clone().or_else(|| current.name.clone()),
            ..wanted.clone()
        } == *current
    }) {
        return false;
    }
    let none = tokio_xmpp::minidom::rxml::Namespace::NONE;
    entry.set_attr(none.clone(), xml_ncname!("jid").to_owned(), jid.as_str());
    entry.set_attr(none.clone(), xml_ncname!("autojoin").to_owned(), "true");
    if let Some(name) = &wanted.name {
        entry.set_attr(none.clone(), xml_ncname!("name").to_owned(), name.as_str());
    }
    for (name, text) in [("nick", &wanted.nick), ("password", &wanted.password)] {
        while entry.remove_child(name, NS_LEGACY).is_some() {}
        if let Some(text) = text {
            entry.append_child(
                Element::builder(name, NS_LEGACY)
                    .append(text.as_str())
                    .build(),
            );
        }
    }
    write(list, jid, None);
    list.append_child(entry);
    true
}

impl Session {
    /// Exists once the lists were read.
    fn legacy_path(&self) -> Option<PathBuf> {
        let dir = self.ctx.storage.account_dir(&self.ctx.account).ok()?;
        Some(dir.join("xmpp-legacy-bookmarks-read"))
    }

    /// Asks for both lists, unless they were read before.
    pub(crate) async fn fetch_legacy_bookmarks(&mut self) -> Result<()> {
        if self
            .legacy_path()
            .is_none_or(|path| caelum_core::fs::read(path).is_ok())
        {
            return Ok(());
        }
        let private = Element::builder("query", NS_PRIVATE)
            .append(Element::builder("storage", NS_LEGACY).build())
            .build();
        self.muc.legacy_waiting = 2;
        for payload in [pep::items_request(NS_LEGACY), private] {
            let iq = Iq::Get {
                from: None,
                to: None,
                id: self.next_id("legacy-bookmarks"),
                payload,
            };
            self.send_muc_iq(iq, MucIq::LegacyBookmarks).await?;
        }
        Ok(())
    }

    /// One of the lists, or `None` where there is none.
    pub(crate) async fn on_legacy_bookmarks(&mut self, list: Option<Element>) -> Result<()> {
        for bookmark in list.iter().flat_map(parse) {
            if self.rooms.contains_key(&bookmark.room) || self.muc.was_removed(&bookmark.room) {
                continue;
            }
            log::info!("{}: joining a room of older bookmarks", self.own);
            let own = || self.own.node().map(|n| n.to_string()).unwrap_or_default();
            let mut room = Room::new(bookmark.nick.unwrap_or_else(own));
            room.name = bookmark.name;
            room.password = bookmark.password;
            self.muc.invitations.remove(&bookmark.room);
            self.rooms.insert(bookmark.room.clone(), room);
            self.save_rooms();
            self.update_room(&bookmark.room);
            // Once joined, it goes into the bookmarks Vireo keeps.
            self.join_presence(&bookmark.room).await?;
        }
        self.muc.legacy_waiting = self.muc.legacy_waiting.saturating_sub(1);
        if self.muc.legacy_waiting == 0
            && let Some(path) = self.legacy_path()
            && let Err(e) = caelum_core::fs::write(path, b"")
        {
            log::warn!("noting that older bookmarks were read: {e}");
        }
        self.write_all_legacy_bookmarks().await
    }

    /// Exists once every room was written to the lists.
    fn legacy_written_path(&self) -> Option<PathBuf> {
        let dir = self.ctx.storage.account_dir(&self.ctx.account).ok()?;
        Some(dir.join("xmpp-legacy-bookmarks-written"))
    }

    /// Tells older clients of every room, unless they were told before.
    /// Called when anything this waits for arrives.
    pub(crate) async fn write_all_legacy_bookmarks(&mut self) -> Result<()> {
        if self.muc.converts_bookmarks != Some(false)
            || self.muc.bookmarks.is_none()
            || self.muc.legacy_waiting > 0
        {
            return Ok(());
        }
        if self.muc.legacy_changes.lists == 0
            && self
                .legacy_written_path()
                .is_some_and(|path| caelum_core::fs::read(path).is_err())
        {
            // Rooms yet to be joined, or published, follow once they are.
            let kept_here = self.muc.bookmarks == Some(false);
            let rooms = self
                .rooms
                .iter()
                .filter(|(_, room)| room.bookmarked || (kept_here && room.joined))
                .map(|(jid, _)| jid.clone());
            self.muc.legacy_changes.waiting.extend(rooms);
            self.muc.legacy_changes.all = true;
        }
        self.write_legacy_bookmarks().await
    }

    /// Tells older clients that the user joined, changed or left a room.
    pub(crate) async fn change_legacy_bookmark(&mut self, room: BareJid) -> Result<()> {
        if self.muc.converts_bookmarks == Some(true) {
            return Ok(());
        }
        self.muc.legacy_changes.waiting.insert(room);
        self.write_legacy_bookmarks().await
    }

    /// Starts writing what waits, by asking for the lists as they are.
    async fn write_legacy_bookmarks(&mut self) -> Result<()> {
        if self.muc.converts_bookmarks != Some(false) {
            return Ok(());
        }
        let changes = &mut self.muc.legacy_changes;
        if changes.lists > 0 || (changes.waiting.is_empty() && !changes.all) {
            return Ok(());
        }
        changes.writing = std::mem::take(&mut changes.waiting);
        changes.lists = 2;
        let private = Element::builder("query", NS_PRIVATE)
            .append(Element::builder("storage", NS_LEGACY).build())
            .build();
        for (place, payload) in [
            (Place::Pep, pep::items_request(NS_LEGACY)),
            (Place::Private, private),
        ] {
            let iq = Iq::Get {
                from: None,
                to: None,
                id: self.next_id("legacy-list"),
                payload,
            };
            self.send_muc_iq(iq, MucIq::LegacyList(place)).await?;
        }
        Ok(())
    }

    /// A list as it is on the server: writes the changes to it.
    pub(crate) async fn on_legacy_list(
        &mut self,
        place: Place,
        result: Result<Option<Element>, StanzaError>,
    ) -> Result<()> {
        let list = match result {
            Ok(payload) => payload.as_ref().and_then(storage).cloned(),
            Err(e) if e.defined_condition == DefinedCondition::ItemNotFound => None,
            // Writing one now could lose what is in it.
            Err(e) => {
                log::info!("older bookmarks: {:?}", e.defined_condition);
                return self.legacy_list_done(place, false).await;
            }
        };
        let mut list = list.unwrap_or_else(|| Element::builder("storage", NS_LEGACY).build());
        let mut changed = false;
        for jid in &self.muc.legacy_changes.writing {
            changed |= write(&mut list, jid, self.rooms.get(jid));
        }
        if !changed {
            return self.legacy_list_done(place, true).await;
        }
        let payload = match place {
            // Only as a private node: rooms' passwords are in it.
            Place::Pep => pep::publish_private_item(NS_LEGACY, "current", list),
            Place::Private => Element::builder("query", NS_PRIVATE).append(list).build(),
        };
        let iq = Iq::Set {
            from: None,
            to: None,
            id: self.next_id("legacy-list"),
            payload,
        };
        self.send_muc_iq(iq, MucIq::LegacyWritten(place)).await
    }

    /// A list is written, or was refused. One place is enough, as not every
    /// server has both.
    pub(crate) async fn legacy_list_done(&mut self, place: Place, written: bool) -> Result<()> {
        log::debug!("bookmarks for older clients in {place:?}: {written}");
        let path = self.legacy_written_path();
        let changes = &mut self.muc.legacy_changes;
        changes.lists = changes.lists.saturating_sub(1);
        if written
            && changes.all
            && let Some(path) = path
            && let Err(e) = caelum_core::fs::write(path, b"")
        {
            log::warn!("noting that older bookmarks were written: {e}");
        }
        if changes.lists > 0 {
            return Ok(());
        }
        changes.writing.clear();
        changes.all = false;
        self.write_legacy_bookmarks().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writing_a_room_keeps_what_else_the_list_holds() {
        let mut list: Element = "<storage xmlns='storage:bookmarks'>\
              <url name='Site' url='https://example.org/'/>\
              <conference jid='quiet@muc.example.org' name='Quiet'/>\
              <conference jid='pond@muc.example.org' name='Old pond' minimize='1'>\
                <nick>Bea</nick><color xmlns='urn:example'>green</color></conference>\
            </storage>"
            .parse()
            .unwrap();
        let pond = BareJid::new("pond@muc.example.org").unwrap();
        let mut room = Room::new("Ann".into());
        room.password = Some("rose".into());
        assert!(write(&mut list, &pond, Some(&room)));
        assert!(!write(&mut list, &pond, Some(&room)));
        assert_eq!(
            parse(&list),
            [LegacyBookmark {
                room: pond.clone(),
                name: Some("Old pond".into()),
                nick: Some("Ann".into()),
                password: Some("rose".into()),
            }]
        );
        let entry = list.children().find(|c| is_for(c, &pond)).unwrap();
        assert_eq!(entry.attr("minimize"), Some("1"));
        assert!(entry.has_child("color", "urn:example"));

        assert!(write(&mut list, &pond, None));
        assert!(!write(&mut list, &pond, None));
        let left: Vec<_> = list.children().map(|c| c.name()).collect();
        assert_eq!(left, ["url", "conference"]);
    }

    #[test]
    fn rooms_to_join_are_read_from_either_place() {
        let list = "<storage xmlns='storage:bookmarks'>
              <conference name='Garden' autojoin='true' jid='garden@muc.example.org'>
                <nick>Ann</nick><password>rose</password>
              </conference>
              <conference autojoin='1' jid='pond@muc.example.org'/>
              <conference name='Quiet' jid='quiet@muc.example.org'/>
              <conference autojoin='1' jid='muc.example.org'/>
              <url name='Site' url='https://example.org/'/>
            </storage>";
        let expected = [
            LegacyBookmark {
                room: BareJid::new("garden@muc.example.org").unwrap(),
                name: Some("Garden".into()),
                nick: Some("Ann".into()),
                password: Some("rose".into()),
            },
            LegacyBookmark {
                room: BareJid::new("pond@muc.example.org").unwrap(),
                name: None,
                nick: None,
                password: None,
            },
        ];
        for wrapped in [
            format!("<query xmlns='jabber:iq:private'>{list}</query>"),
            format!(
                "<pubsub xmlns='http://jabber.org/protocol/pubsub'>\
                 <items node='storage:bookmarks'><item id='current'>{list}</item></items></pubsub>"
            ),
        ] {
            assert_eq!(parse(&wrapped.parse().unwrap()), expected);
        }
    }
}
