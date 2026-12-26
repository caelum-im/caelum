// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Private messages to a room's occupants (XEP-0045 §7.5): one-to-one
//! chats with someone known only by their nickname in a room.
//!
//! The rest of the session keys conversations by bare JID, while these
//! go to an occupant's full JID (`room@service/nick`). Each gets a bare
//! JID of its own on the room's service, whose local part holds the room
//! and the nickname, hex-encoded, around an escaped `/` (`\2f`, XEP-0106).
//! Hex keeps the nickname's case, which a local part would fold, so the
//! occupant's address comes back from the key alone.

use caelum_core::ConversationId;
use tokio_xmpp::jid::{BareJid, FullJid};
use tokio_xmpp::minidom::Element;
use tokio_xmpp::parsers::ns;

use crate::Session;

const SEPARATOR: &str = "\\2f";

fn hex(text: &str) -> String {
    text.bytes().map(|b| format!("{b:02x}")).collect()
}

fn unhex(hex: &str) -> Option<String> {
    if hex.is_empty() || !hex.len().is_multiple_of(2) {
        return None;
    }
    let bytes = (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(hex.get(i..i + 2)?, 16).ok())
        .collect::<Option<Vec<u8>>>()?;
    String::from_utf8(bytes).ok()
}

/// The conversation of private messages with a room's occupant.
pub fn key(occupant: &FullJid) -> Option<BareJid> {
    let room = occupant.to_bare();
    let node = format!(
        "{}{SEPARATOR}{}",
        hex(room.node()?.as_str()),
        hex(occupant.resource().as_str())
    );
    BareJid::new(&format!("{node}@{}", room.domain())).ok()
}

/// The occupant a conversation of private messages is with.
pub fn occupant(key: &BareJid) -> Option<FullJid> {
    let (room, nick) = key.node()?.as_str().split_once(SEPARATOR)?;
    let (room, nick) = (unhex(room)?, unhex(nick)?);
    FullJid::new(&format!("{room}@{}/{nick}", key.domain())).ok()
}

/// What private messages carry, so that servers and clients tell them
/// from ordinary chats (XEP-0045 §7.5).
pub fn marker() -> Element {
    Element::builder("x", ns::MUC_USER).build()
}

impl Session {
    /// The name a private chat goes by: the nickname, and the room.
    pub(crate) fn private_chat_name(&self, occupant: &FullJid) -> String {
        let room = self.room_conversation(&occupant.to_bare());
        format!("{} ({})", occupant.resource(), room.name)
    }

    /// Names the private chats of a room anew, once the room's own name
    /// is known or changed.
    pub(crate) fn rename_private_chats(&mut self, room: &BareJid) {
        let chats: Vec<(BareJid, FullJid)> = self
            .roster
            .keys()
            .filter_map(|jid| Some((jid.clone(), occupant(jid)?)))
            .filter(|(_, o)| o.to_bare() == *room)
            .collect();
        for (jid, occupant) in chats {
            let name = self.private_chat_name(&occupant);
            if let Some(entry) = self.roster.get_mut(&jid)
                && entry.name != name
            {
                entry.name = name;
                self.ctx
                    .events
                    .send(caelum_core::RoomEvent::ConversationUpserted(entry.clone()));
            }
        }
    }

    /// Opens a private chat with a room's occupant, as the members list
    /// asks.
    pub(crate) fn open_private_chat(&mut self, occupant: &FullJid) -> anyhow::Result<()> {
        let room = occupant.to_bare();
        let Some(own_nick) = self.rooms.get(&room).filter(|r| r.joined).map(|r| &r.nick) else {
            anyhow::bail!("you are not in {room}");
        };
        if occupant.resource().as_str() == own_nick {
            anyhow::bail!("that is you");
        }
        let jid = key(occupant)
            .ok_or_else(|| anyhow::anyhow!("{occupant} cannot get private messages"))?;
        let fresh = self.direct_conversation(&jid, jid.as_str());
        let conversation = self.roster.entry(jid.clone()).or_insert(fresh).clone();
        self.ctx
            .events
            .send(caelum_core::RoomEvent::ConversationUpserted(conversation));
        self.ctx
            .events
            .send(caelum_core::RoomEvent::ConversationReady(ConversationId(
                jid.to_string(),
            )));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn occupants_come_back_from_their_key() {
        let ann = FullJid::new("Book.Club@conference.example.org/Ann Smith @ home").unwrap();
        let jid = key(&ann).unwrap();
        assert_eq!(jid.domain().as_str(), "conference.example.org");
        assert_eq!(occupant(&jid).unwrap(), ann);
        // Contacts and rooms are not private chats.
        assert_eq!(
            super::occupant(&BareJid::new("ann@example.org").unwrap()),
            None
        );
        assert_eq!(
            super::occupant(&BareJid::new("a\\2fb@example.org").unwrap()),
            None
        );
    }
}
