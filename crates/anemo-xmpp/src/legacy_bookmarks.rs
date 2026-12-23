//! Bookmarks of older clients (XEP-0048): one list of rooms, kept in a PEP
//! node or, before that, in private XML storage (XEP-0049). Many servers
//! turn them into those Anemo keeps (XEP-0402); for the others Anemo reads
//! the lists once for each account, and joins the rooms they join at
//! sign-in. Reading them only once keeps rooms the user leaves later from
//! coming back.

use std::path::PathBuf;

use anyhow::Result;
use tokio_xmpp::jid::BareJid;
use tokio_xmpp::minidom::Element;
use tokio_xmpp::parsers::iq::Iq;

use crate::muc::{MucIq, Room};
use crate::{Session, pep};

/// The namespace of the list, and the PEP node with it.
const NS_LEGACY: &str = "storage:bookmarks";
const NS_PRIVATE: &str = "jabber:iq:private";

#[derive(Debug, PartialEq)]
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
            .is_none_or(|path| anemo_core::fs::read(path).is_ok())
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
            // Once joined, it goes into the bookmarks Anemo keeps.
            self.join_presence(&bookmark.room).await?;
        }
        self.muc.legacy_waiting = self.muc.legacy_waiting.saturating_sub(1);
        if self.muc.legacy_waiting == 0
            && let Some(path) = self.legacy_path()
            && let Err(e) = anemo_core::fs::write(path, b"")
        {
            log::warn!("noting that older bookmarks were read: {e}");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
