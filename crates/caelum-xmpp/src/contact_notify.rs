// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! The notification levels of one-to-one chats, shared between the user's
//! Vireo clients. XEP-0492 says how a level is written but names no place
//! for those of contacts, and among the room bookmarks other clients would
//! take a contact for a room. So they are in a private PEP node of
//! Vireo's own, an item for each contact, by address.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use anyhow::Result;
use caelum_core::NotifyLevel;
use tokio_xmpp::jid::BareJid;
use tokio_xmpp::minidom::Element;
use tokio_xmpp::parsers::message::Message as XmppMessage;
use tokio_xmpp::parsers::ns;
use tokio_xmpp::parsers::stanza_error::{DefinedCondition, StanzaError};

use crate::{Session, notify_sync, pep};

pub const NODE: &str = "https://caelum.im/protocol/chat-notify";
pub const NOTIFY: &str = "https://caelum.im/protocol/chat-notify+notify";

#[derive(Default)]
pub struct ContactNotifySession {
    pub iqs: HashMap<String, ContactNotifyIq>,
    /// Contacts whose level the user changed here, which the server does
    /// not have yet. Kept on this device until it does.
    unsaved: HashSet<BareJid>,
    /// What each item holds, to keep what other kinds of clients set.
    items: HashMap<BareJid, Vec<Element>>,
    /// The items came in this stream: publishing undoes nothing unseen.
    fetched: bool,
}

pub enum ContactNotifyIq {
    Fetch,
    Publish(BareJid, NotifyLevel),
}

/// The contacts the items of the node name, each with its settings.
fn read_items(items: &Element, namespace: &str) -> Vec<(BareJid, Vec<Element>)> {
    items
        .children()
        .filter(|item| item.is("item", namespace))
        .filter_map(|item| {
            let contact = BareJid::new(item.attr("id")?).ok()?;
            let chat = item.get_child("chat", NODE)?;
            Some((contact, chat.children().cloned().collect()))
        })
        .collect()
}

fn chat(settings: &[Element]) -> Element {
    Element::builder("chat", NODE)
        .append_all(settings.iter().cloned())
        .build()
}

impl Session {
    fn unsaved_levels_path(&self) -> Option<PathBuf> {
        let dir = self.ctx.storage.account_dir(&self.ctx.account).ok()?;
        Some(dir.join("xmpp-notifications-unsaved.json"))
    }

    pub(crate) fn load_unsaved_levels(&mut self) {
        let saved: Vec<String> = self
            .unsaved_levels_path()
            .and_then(|p| caelum_core::fs::read(p).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        self.contact_notify.unsaved = saved
            .iter()
            .filter_map(|jid| BareJid::new(jid).ok())
            .collect();
    }

    fn save_unsaved_levels(&self) {
        let unsaved: Vec<&str> = self
            .contact_notify
            .unsaved
            .iter()
            .map(|jid| jid.as_str())
            .collect();
        if let Some(path) = self.unsaved_levels_path()
            && let Err(e) = serde_json::to_vec(&unsaved)
                .map_err(anyhow::Error::from)
                .and_then(|b| caelum_core::fs::write(path, b).map_err(Into::into))
        {
            log::error!("saving notification settings: {e:#}");
        }
    }

    /// Fetches the levels, for what other clients changed meanwhile.
    pub(crate) async fn contact_notify_stream_started(&mut self) -> Result<()> {
        self.contact_notify.iqs.clear();
        self.contact_notify.fetched = false;
        let id = self.next_id("chat-notify");
        self.contact_notify
            .iqs
            .insert(id.clone(), ContactNotifyIq::Fetch);
        let request = pep::items_request(NODE);
        self.send(crate::iq_get(id, None, request).into()).await
    }

    /// The user chose a contact's level here.
    pub(crate) async fn contact_notify_changed(&mut self, contact: &BareJid) -> Result<()> {
        // Someone in a room goes by an address only this client makes up.
        if crate::pm::occupant(contact).is_some() {
            return Ok(());
        }
        self.contact_notify.unsaved.insert(contact.clone());
        self.save_unsaved_levels();
        if self.contact_notify.fetched {
            self.publish_contact_level(contact).await?;
        }
        Ok(())
    }

    async fn publish_contact_level(&mut self, contact: &BareJid) -> Result<()> {
        let level = self.notify_level(contact);
        let settings = self
            .contact_notify
            .items
            .entry(contact.clone())
            .or_default();
        notify_sync::write(settings, level, crate::CLIENT_TYPE);
        let request = pep::publish_private(NODE, contact.as_str(), chat(settings));
        let id = self.next_id("chat-notify");
        self.contact_notify
            .iqs
            .insert(id.clone(), ContactNotifyIq::Publish(contact.clone(), level));
        self.send(crate::iq_set(id, None, request).into()).await
    }

    /// Takes over what the items say, but for what the user changed here
    /// since.
    fn contact_levels_came(&mut self, items: Vec<(BareJid, Vec<Element>)>) {
        for (contact, settings) in items {
            let level = notify_sync::read(&settings, crate::CLIENT_TYPE).unwrap_or_default();
            self.contact_notify.items.insert(contact.clone(), settings);
            if !self.contact_notify.unsaved.contains(&contact) && !self.rooms.contains_key(&contact)
            {
                self.notify_synced(&contact, level);
            }
        }
    }

    /// A change from another of the user's clients; `true` if the message
    /// was one.
    pub(crate) fn on_contact_notify_event(&mut self, message: &XmppMessage) -> bool {
        let Some(items) = message
            .payloads
            .iter()
            .find(|p| p.is("event", ns::PUBSUB_EVENT))
            .and_then(|event| event.get_child("items", ns::PUBSUB_EVENT))
            .filter(|items| items.attr("node") == Some(NODE))
        else {
            return false;
        };
        // Only the account's own node speaks for the user.
        let own = message
            .from
            .as_ref()
            .is_none_or(|from| from.to_bare() == self.own);
        if own {
            self.contact_levels_came(read_items(items, ns::PUBSUB_EVENT));
        }
        true
    }

    pub(crate) async fn on_contact_notify_iq(
        &mut self,
        kind: ContactNotifyIq,
        result: Result<Option<Element>, StanzaError>,
    ) -> Result<()> {
        match (kind, result) {
            (ContactNotifyIq::Fetch, result) => {
                let items = match result {
                    Ok(pubsub) => pubsub
                        .as_ref()
                        .and_then(|p| p.get_child("items", ns::PUBSUB))
                        .map(|items| read_items(items, ns::PUBSUB))
                        .unwrap_or_default(),
                    // No node yet.
                    Err(e) if e.defined_condition == DefinedCondition::ItemNotFound => Vec::new(),
                    Err(e) => {
                        log::info!("no place for chats' levels: {:?}", e.defined_condition);
                        return Ok(());
                    }
                };
                let known: HashSet<BareJid> = items.iter().map(|(jid, _)| jid.clone()).collect();
                self.contact_levels_came(items);
                self.contact_notify.fetched = true;
                // Changed while offline, or set before they were shared.
                let waiting: Vec<BareJid> = self
                    .notify_levels
                    .keys()
                    .filter(|jid| self.listed.contains_key(*jid) && !known.contains(*jid))
                    .chain(&self.contact_notify.unsaved)
                    .filter(|jid| !self.rooms.contains_key(*jid))
                    .cloned()
                    .collect::<HashSet<_>>()
                    .into_iter()
                    .collect();
                for contact in waiting {
                    self.publish_contact_level(&contact).await?;
                }
            }
            (ContactNotifyIq::Publish(contact, level), Ok(_)) => {
                // Unless the user changed it again meanwhile.
                if self.notify_level(&contact) == level
                    && self.contact_notify.unsaved.remove(&contact)
                {
                    self.save_unsaved_levels();
                }
            }
            (ContactNotifyIq::Publish(contact, _), Err(e)) => {
                log::warn!("sharing the level of {contact}: {:?}", e.defined_condition);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_level_comes_back_as_published() {
        let contact = BareJid::new("ann@example.org").unwrap();
        let mut settings = Vec::new();
        notify_sync::write(&mut settings, NotifyLevel::Off, "pc");
        let request = pep::publish_private(NODE, contact.as_str(), chat(&settings));
        let item = request
            .get_child("publish", ns::PUBSUB)
            .and_then(|p| p.get_child("item", ns::PUBSUB))
            .unwrap();
        let items = Element::builder("items", ns::PUBSUB)
            .append(item.clone())
            .build();
        let [(jid, read)] = &read_items(&items, ns::PUBSUB)[..] else {
            panic!("one item");
        };
        assert_eq!(*jid, contact);
        assert_eq!(notify_sync::read(read, "phone"), Some(NotifyLevel::Off));
        // Only the user's own clients may read it.
        assert!(String::from(&request).contains("whitelist"));
    }
}
