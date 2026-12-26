// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Names people choose for themselves (User Nickname, XEP-0172): the
//! user's, for their contacts through PEP and with a request to add
//! someone, and those of others. A name the user gave a contact in the
//! roster goes before the one they chose.

use std::collections::HashMap;
use std::path::PathBuf;

use anyhow::Result;
use caelum_core::{AccountEvent, RoomEvent};
use tokio_xmpp::jid::{BareJid, Jid};
use tokio_xmpp::minidom::Element;
use tokio_xmpp::minidom::rxml::xml_ncname;
use tokio_xmpp::parsers::message::Message as XmppMessage;
use tokio_xmpp::parsers::ns;
use tokio_xmpp::parsers::presence::Presence;

use crate::Session;
use crate::account::{AccountIq, publish};

/// Asks the server to push contacts' names.
pub const NOTIFY: &str = "http://jabber.org/protocol/nick+notify";
/// The longest name shown, in characters.
const LONGEST: usize = 80;

/// The name in a `<nick/>`, on one line and without characters that turn
/// the text around it; `None` for an empty one, which takes a name back.
fn read(nick: &Element) -> Option<String> {
    let turns = |c: char| matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    let name: String = nick
        .text()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .filter(|c| !c.is_control() && !turns(*c))
        .take(LONGEST)
        .collect();
    Some(name.trim().to_owned()).filter(|name| !name.is_empty())
}

pub fn element(name: &str) -> Element {
    Element::builder("nick", ns::NICK).append(name).build()
}

/// The name a stanza carries, which its sender chose.
fn carried(payloads: &[Element]) -> Option<String> {
    payloads
        .iter()
        .find(|p| p.is("nick", ns::NICK))
        .and_then(read)
}

impl Session {
    fn nicknames_path(&self) -> Option<PathBuf> {
        let dir = self.ctx.storage.account_dir(&self.ctx.account).ok()?;
        Some(dir.join("xmpp-nicknames.json"))
    }

    pub(crate) fn load_nicknames(&mut self) {
        let saved: HashMap<String, String> = self
            .nicknames_path()
            .and_then(|p| caelum_core::fs::read(p).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        self.nicknames = saved
            .into_iter()
            .filter_map(|(jid, name)| Some((BareJid::new(&jid).ok()?, name)))
            .collect();
        if let Some(own) = self.nicknames.get(&self.own) {
            self.ctx
                .events
                .send(AccountEvent::OwnName(Some(own.clone())));
        }
    }

    fn save_nicknames(&self) {
        let names: HashMap<String, &String> = self
            .nicknames
            .iter()
            .map(|(jid, name)| (jid.to_string(), name))
            .collect();
        if let Some(path) = self.nicknames_path()
            && let Err(e) = serde_json::to_vec(&names)
                .map_err(anyhow::Error::from)
                .and_then(|b| caelum_core::fs::write(path, b).map_err(Into::into))
        {
            log::error!("saving nicknames: {e:#}");
        }
    }

    /// What to call someone: as the user named them, else as they call
    /// themselves, else by their address. The name of someone outside the
    /// contacts comes with their address, as anyone may take any name.
    pub(crate) fn name_of(&self, jid: &BareJid) -> String {
        let listed = self.listed.get(jid);
        if let Some(name) = listed.and_then(|l| l.name.clone()) {
            return name;
        }
        match self.nicknames.get(jid) {
            Some(name) if listed.is_some() => name.clone(),
            Some(name) => format!("{name} ({jid})"),
            None => jid.to_string(),
        }
    }

    /// Handles a pushed name; `true` if the message was one.
    pub(crate) fn on_nickname_event(&mut self, message: &XmppMessage) -> bool {
        let Some(items) = message
            .payloads
            .iter()
            .find(|p| p.is("event", ns::PUBSUB_EVENT))
            .and_then(|event| event.get_child("items", ns::PUBSUB_EVENT))
            .filter(|items| items.attr("node") == Some(ns::NICK))
        else {
            return false;
        };
        let from = message
            .from
            .as_ref()
            .map(Jid::to_bare)
            .unwrap_or_else(|| self.own.clone());
        let name = items
            .children()
            .find(|c| c.is("item", ns::PUBSUB_EVENT))
            .and_then(|item| item.get_child("nick", ns::NICK))
            .and_then(read);
        self.chose_name(from, name);
        true
    }

    /// Asks for the names of contacts whose presence the user has just
    /// begun to see, or who begin to see the user's. The server pushes
    /// later changes, but may have pushed the name before that.
    pub(crate) async fn ask_new_names(&mut self) -> Result<()> {
        for contact in std::mem::take(&mut self.unnamed) {
            let request = Element::builder("pubsub", ns::PUBSUB)
                .append(
                    Element::builder("items", ns::PUBSUB)
                        .attr(xml_ncname!("node").into(), ns::NICK)
                        .attr(xml_ncname!("max_items").into(), "1")
                        .build(),
                )
                .build();
            let id = self.next_id("nick");
            let kind = AccountIq::NicknameOf(contact.clone());
            self.account.iqs.insert(id.clone(), kind);
            self.send(crate::iq_get(id, Some(contact.into()), request).into())
                .await?;
        }
        Ok(())
    }

    pub(crate) fn on_name_of(&mut self, contact: BareJid, payload: Option<&Element>) {
        let name = payload
            .and_then(|pubsub| pubsub.get_child("items", ns::PUBSUB))
            .and_then(|items| items.children().find(|c| c.is("item", ns::PUBSUB)))
            .and_then(|item| item.get_child("nick", ns::NICK))
            .and_then(read);
        // A request may have brought one that they did not publish.
        if name.is_some() {
            self.chose_name(contact, name);
        }
    }

    /// The name that comes with a request, which only matters while they
    /// are not in the contacts, whose names come through PEP.
    pub(crate) fn on_request_name(&mut self, from: &BareJid, presence: &Presence) {
        if let Some(name) = carried(&presence.payloads)
            && !self.nicknames.contains_key(from)
        {
            self.chose_name(from.clone(), Some(name));
        }
    }

    pub(crate) fn chose_name(&mut self, jid: BareJid, name: Option<String>) {
        if self.nicknames.get(&jid) == name.as_ref() {
            return;
        }
        match &name {
            Some(name) => self.nicknames.insert(jid.clone(), name.clone()),
            None => self.nicknames.remove(&jid),
        };
        self.save_nicknames();
        if jid == self.own {
            self.ctx.events.send(AccountEvent::OwnName(name));
            return;
        }
        let name = self.name_of(&jid);
        if let Some(entry) = self.roster.get_mut(&jid)
            && entry.name != name
        {
            entry.name = name;
            self.ctx
                .events
                .send(RoomEvent::ConversationUpserted(entry.clone()));
        }
    }

    /// Publishes the user's name for their contacts, or with an empty one,
    /// takes it back.
    pub(crate) async fn set_display_name(&mut self, name: &str) -> Result<()> {
        let nick = element(name.trim());
        let name = read(&nick);
        // Without options, only contacts who see the user's presence can
        // read it.
        let request = publish(ns::NICK, Some("current"), nick, false);
        self.send_account_iq(None, request, AccountIq::Nickname(name))
            .await
    }

    /// A request to see someone's presence, with the user's name.
    pub(crate) fn contact_request_to(&self, jid: &BareJid) -> Presence {
        let mut request = Presence::subscribe().with_to(jid.clone());
        if let Some(name) = self.nicknames.get(&self.own) {
            request.payloads.push(element(name));
        }
        request
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_one_tidy_line() {
        let name = |text: &str| read(&element(text));
        assert_eq!(name(" Ann\n Smith "), Some("Ann Smith".to_owned()));
        assert_eq!(name("Ann\u{202e}htimS"), Some("AnnhtimS".to_owned()));
        assert_eq!(name(" \u{202e} "), None);
        assert_eq!(name(&"a".repeat(500)).unwrap().len(), LONGEST);
    }
}
