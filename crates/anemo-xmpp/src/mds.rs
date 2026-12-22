//! Displayed Markers synced between the user's own clients (Message
//! Displayed Synchronization, XEP-0490): reading a conversation here tells
//! the other clients, through a private PEP node, and reading it there
//! clears its unread count and notifications here.

use std::collections::HashMap;

use anemo_core::RoomEvent;
use anyhow::Result;
use tokio_xmpp::jid::BareJid;
use tokio_xmpp::minidom::Element;
use tokio_xmpp::minidom::rxml::xml_ncname;
use tokio_xmpp::parsers::message::Message as XmppMessage;
use tokio_xmpp::parsers::ns;
use tokio_xmpp::parsers::stanza_error::StanzaError;

use crate::Session;

/// The PEP node, one item per conversation, by its address.
pub const NODE: &str = "urn:xmpp:mds:displayed:0";
pub const NOTIFY: &str = "urn:xmpp:mds:displayed:0+notify";

#[derive(Default)]
pub struct MdsSession {
    pub iqs: HashMap<String, MdsIq>,
    /// What this client last published, or learned, for each
    /// conversation: the archive id of the last message read.
    displayed: HashMap<BareJid, String>,
    /// The server refused the node's options: publishing is off.
    unsupported: bool,
}

pub enum MdsIq {
    /// Every conversation's marker, at the start of a stream.
    Fetch,
    Publish,
}

/// The item for a conversation read up to the message `archive` knows as
/// `id`.
fn displayed(by: &BareJid, id: &str) -> Element {
    Element::builder("displayed", NODE)
        .append(
            Element::builder("stanza-id", ns::SID)
                .attr(xml_ncname!("id").into(), id)
                .attr(xml_ncname!("by").into(), by.as_str())
                .build(),
        )
        .build()
}

/// A publish of the marker for `conversation`, private to the account and
/// kept for every conversation (XEP-0490 §4).
fn publish_request(conversation: &BareJid, item: Element) -> Element {
    let field = |var: &str, value: &str| {
        Element::builder("field", ns::DATA_FORMS)
            .attr(xml_ncname!("var").into(), var)
            .append(
                Element::builder("value", ns::DATA_FORMS)
                    .append(value)
                    .build(),
            )
            .build()
    };
    Element::builder("pubsub", ns::PUBSUB)
        .append(
            Element::builder("publish", ns::PUBSUB)
                .attr(xml_ncname!("node").into(), NODE)
                .append(
                    Element::builder("item", ns::PUBSUB)
                        .attr(xml_ncname!("id").into(), conversation.as_str())
                        .append(item)
                        .build(),
                )
                .build(),
        )
        .append(
            Element::builder("publish-options", ns::PUBSUB)
                .append(
                    Element::builder("x", ns::DATA_FORMS)
                        .attr(xml_ncname!("type").into(), "submit")
                        .append(
                            Element::builder("field", ns::DATA_FORMS)
                                .attr(xml_ncname!("var").into(), "FORM_TYPE")
                                .attr(xml_ncname!("type").into(), "hidden")
                                .append(
                                    Element::builder("value", ns::DATA_FORMS)
                                        .append("http://jabber.org/protocol/pubsub#publish-options")
                                        .build(),
                                )
                                .build(),
                        )
                        .append(field("pubsub#persist_items", "true"))
                        .append(field("pubsub#max_items", "max"))
                        .append(field("pubsub#send_last_published_item", "never"))
                        .append(field("pubsub#access_model", "whitelist"))
                        .build(),
                )
                .build(),
        )
        .build()
}

/// The conversations the items of the node name, each with the archive
/// id of its last message read and the archive that assigned it.
fn read_items(items: &Element, namespace: &str) -> Vec<(BareJid, String, BareJid)> {
    items
        .children()
        .filter(|item| item.is("item", namespace))
        .filter_map(|item| {
            let conversation = BareJid::new(item.attr("id")?).ok()?;
            let stanza_id = item
                .get_child("displayed", NODE)?
                .get_child("stanza-id", ns::SID)?;
            let by = BareJid::new(stanza_id.attr("by")?).ok()?;
            Some((conversation, stanza_id.attr("id")?.to_owned(), by))
        })
        .collect()
}

impl MdsSession {
    /// The archive id of the last message read in a conversation.
    pub fn read_up_to(&self, conversation: &BareJid) -> Option<&String> {
        self.displayed.get(conversation)
    }
}

impl Session {
    /// The archive that keeps a conversation: the room's, or the
    /// account's.
    fn archive_of(&self, conversation: &BareJid) -> BareJid {
        if self.rooms.contains_key(conversation) {
            conversation.clone()
        } else {
            self.own.clone()
        }
    }

    /// Fetches every conversation's marker, for what other clients read
    /// while this one was away.
    pub(crate) async fn mds_stream_started(&mut self) -> Result<()> {
        let id = self.next_id("mds");
        self.mds.iqs.insert(id.clone(), MdsIq::Fetch);
        let payload = Element::builder("pubsub", ns::PUBSUB)
            .append(
                Element::builder("items", ns::PUBSUB)
                    .attr(xml_ncname!("node").into(), NODE)
                    .build(),
            )
            .build();
        self.send(crate::iq_get(id, None, payload).into()).await
    }

    /// Tells the user's other clients the conversation is read up to its
    /// latest message.
    pub(crate) async fn publish_displayed(&mut self, conversation: &BareJid) -> Result<()> {
        if self.mds.unsupported {
            return Ok(());
        }
        let Some(latest) = self.timelines.latest_archive_id(conversation) else {
            return Ok(());
        };
        if self.mds.displayed.get(conversation) == Some(&latest) {
            return Ok(());
        }
        self.mds
            .displayed
            .insert(conversation.clone(), latest.clone());
        let item = displayed(&self.archive_of(conversation), &latest);
        let id = self.next_id("mds");
        self.mds.iqs.insert(id.clone(), MdsIq::Publish);
        let payload = publish_request(conversation, item);
        self.send(crate::iq_set(id, None, payload).into()).await
    }

    /// A marker from another of the user's clients; `true` if the message
    /// was one.
    pub(crate) fn on_mds_event(&mut self, message: &XmppMessage) -> bool {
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
        if message
            .from
            .as_ref()
            .is_none_or(|from| from.to_bare() == self.own)
        {
            for (conversation, id, by) in read_items(items, ns::PUBSUB_EVENT) {
                self.read_elsewhere(conversation, id, by);
            }
        }
        true
    }

    pub(crate) fn on_mds_iq(&mut self, kind: MdsIq, result: Result<Option<Element>, StanzaError>) {
        match (kind, result) {
            (MdsIq::Fetch, Ok(Some(pubsub))) => {
                let Some(items) = pubsub.get_child("items", ns::PUBSUB) else {
                    return;
                };
                for (conversation, id, by) in read_items(items, ns::PUBSUB) {
                    self.read_elsewhere(conversation, id, by);
                }
            }
            // No node yet: nothing was read anywhere.
            (MdsIq::Fetch, _) => {}
            (MdsIq::Publish, Ok(_)) => {}
            (MdsIq::Publish, Err(error)) => {
                log::info!("the server refused the displayed markers node: {error:?}");
                self.mds.unsupported = true;
            }
        }
    }

    /// Another client read `conversation` up to the message its archive,
    /// `by`, knows as `id`: only what came after stays unread here.
    fn read_elsewhere(&mut self, conversation: BareJid, id: String, by: BareJid) {
        // Ids are only unique in the archive that assigned them.
        if by != self.archive_of(&conversation) {
            return;
        }
        self.mds.displayed.insert(conversation.clone(), id.clone());
        let Some(unread) = self.timelines.unread_after(&conversation, &id) else {
            return;
        };
        if let Some(room) = self.rooms.get_mut(&conversation) {
            if room.unread <= unread {
                return;
            }
            room.unread = unread;
            if unread == 0 {
                room.mentions = 0;
            }
            room.mentions = room.mentions.min(unread);
            self.update_room(&conversation);
        } else if let Some(contact) = self.roster.get_mut(&conversation) {
            if contact.unread <= unread {
                return;
            }
            contact.unread = unread;
            self.ctx
                .events
                .send(RoomEvent::ConversationUpserted(contact.clone()));
        } else {
            return;
        }
        if unread == 0 {
            // The other client sent the contact its own marker.
            self.unmarked.remove(&conversation);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_marker_names_the_archive_and_its_id() {
        let room = BareJid::new("garden@conference.example.org").unwrap();
        let request = publish_request(&room, displayed(&room, "abc"));
        let item = request
            .get_child("publish", ns::PUBSUB)
            .unwrap()
            .get_child("item", ns::PUBSUB)
            .unwrap();
        assert_eq!(item.attr("id"), Some(room.as_str()));
        let wrapped = Element::builder("items", ns::PUBSUB)
            .append(item.clone())
            .build();
        assert_eq!(
            read_items(&wrapped, ns::PUBSUB),
            [(room.clone(), "abc".to_owned(), room)]
        );
        assert!(String::from(&request).contains("whitelist"));
    }
}
