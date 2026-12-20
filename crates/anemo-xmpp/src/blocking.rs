//! Blocking people (XEP-0191), and reporting spam or abuse while blocking
//! them (XEP-0377).
//!
//! The server keeps the block list, so it applies to every client of the
//! account, and drops what blocked addresses send. The UI calls blocking
//! "ignoring" on Matrix; here it is the same list.

use std::collections::{BTreeSet, HashMap};

use anemo_core::{BackendEvent, ConversationId, ReportTarget};
use anyhow::{Result, anyhow, bail};
use tokio_xmpp::jid::{BareJid, Jid};
use tokio_xmpp::minidom::Element;
use tokio_xmpp::minidom::rxml::xml_ncname;
use tokio_xmpp::parsers::ns;
use tokio_xmpp::parsers::stanza_error::StanzaError;

use crate::Session;

/// Spam and abuse reports (XEP-0377).
const NS_REPORTING: &str = "urn:xmpp:reporting:1";
/// Unique and Stable Stanza IDs (XEP-0359), naming a reported message.
const NS_SID: &str = "urn:xmpp:sid:0";

pub enum BlockIq {
    /// The block list, asked for on each new stream.
    List,
    /// Blocking or unblocking someone, by address, maybe with a report.
    Change {
        address: String,
        block: bool,
        report: bool,
    },
}

#[derive(Default)]
pub struct BlockSession {
    pub iqs: HashMap<String, BlockIq>,
    /// Blocked addresses: people, full JIDs or whole domains.
    blocked: BTreeSet<String>,
    /// The server answered the block list request with an error: it does
    /// not block.
    unsupported: bool,
}

/// Why something is reported, as XEP-0377 names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReportReason {
    /// Unwanted messages, mostly from strangers.
    Spam,
    Abuse,
}

impl ReportReason {
    fn urn(self) -> &'static str {
        match self {
            ReportReason::Spam => "urn:xmpp:reporting:spam",
            ReportReason::Abuse => "urn:xmpp:reporting:abuse",
        }
    }
}

/// A report that goes with a block.
pub struct Report<'a> {
    pub reason: ReportReason,
    /// What the user wrote.
    pub text: &'a str,
    /// The reported message, as the archive that holds it (`by`) knows it:
    /// archive, then id.
    pub message: Option<(&'a str, &'a str)>,
}

/// A `<block/>` for `address`, with a report when given.
pub fn block_element(address: &str, report: Option<Report<'_>>) -> Element {
    let mut item = Element::builder("item", ns::BLOCKING).attr(xml_ncname!("jid").into(), address);
    if let Some(Report {
        reason,
        text,
        message,
    }) = report
    {
        let mut report = Element::builder("report", NS_REPORTING)
            .attr(xml_ncname!("reason").into(), reason.urn());
        if let Some((by, id)) = message {
            report = report.append(
                Element::builder("stanza-id", NS_SID)
                    .attr(xml_ncname!("by").into(), by)
                    .attr(xml_ncname!("id").into(), id)
                    .build(),
            );
        }
        let text = text.trim();
        if !text.is_empty() {
            report = report.append(Element::builder("text", NS_REPORTING).append(text).build());
        }
        item = item.append(report.build());
    }
    Element::builder("block", ns::BLOCKING)
        .append(item.build())
        .build()
}

pub fn unblock_element(address: &str) -> Element {
    Element::builder("unblock", ns::BLOCKING)
        .append(
            Element::builder("item", ns::BLOCKING)
                .attr(xml_ncname!("jid").into(), address)
                .build(),
        )
        .build()
}

/// The addresses a `<blocklist/>`, `<block/>` or `<unblock/>` names.
pub fn items(element: &Element) -> Vec<String> {
    element
        .children()
        .filter(|c| c.is("item", ns::BLOCKING))
        .filter_map(|c| c.attr("jid"))
        .filter_map(|jid| Jid::new(jid).ok())
        .map(|jid| jid.to_string())
        .collect()
}

fn reason(error: &StanzaError) -> String {
    error
        .texts
        .values()
        .next()
        .cloned()
        .unwrap_or_else(|| format!("{:?}", error.defined_condition))
}

impl Session {
    /// Asks for the block list, on each new stream.
    pub(crate) async fn blocking_stream_started(&mut self) -> Result<()> {
        let id = self.next_id("blocklist");
        self.blocking.iqs.insert(id.clone(), BlockIq::List);
        let request = Element::builder("blocklist", ns::BLOCKING).build();
        self.send(crate::iq_get(id, None, request).into()).await
    }

    fn publish_blocked(&self) {
        self.ctx.events.send(BackendEvent::IgnoredUsers(
            self.blocking.blocked.iter().cloned().collect(),
        ));
    }

    pub(crate) fn on_block_iq(
        &mut self,
        kind: BlockIq,
        result: Result<Option<Element>, StanzaError>,
    ) {
        match (kind, result) {
            (BlockIq::List, Ok(payload)) => {
                self.blocking.unsupported = false;
                self.blocking.blocked = payload
                    .as_ref()
                    .map(items)
                    .unwrap_or_default()
                    .into_iter()
                    .collect();
                self.publish_blocked();
            }
            (BlockIq::List, Err(error)) => {
                log::info!("xmpp: no block list: {error:?}");
                self.blocking.unsupported = true;
            }
            // The server pushes the change to every client, this one too
            // (XEP-0191 §3.3), but it may come after this answer.
            (
                BlockIq::Change {
                    address,
                    block,
                    report,
                },
                Ok(_),
            ) => {
                if report {
                    self.ctx.events.send(BackendEvent::Done(format!(
                        "Reported and blocked {address}"
                    )));
                }
                let changed = if block {
                    self.blocking.blocked.insert(address)
                } else {
                    self.blocking.blocked.remove(&address)
                };
                if changed {
                    self.publish_blocked();
                }
            }
            (
                BlockIq::Change {
                    address,
                    block,
                    report,
                },
                Err(error),
            ) => {
                let what = match (block, report) {
                    (_, true) => "take the report about",
                    (true, false) => "block",
                    (false, false) => "unblock",
                };
                self.ctx.events.error(format!(
                    "The server did not {what} {address}: {}",
                    reason(&error)
                ));
            }
        }
    }

    /// A block or unblock the server pushed, as made by any client of the
    /// account. Returns whether `payload` was one.
    pub(crate) fn on_block_push(&mut self, payload: &Element) -> bool {
        if payload.is("block", ns::BLOCKING) {
            self.blocking.blocked.extend(items(payload));
        } else if payload.is("unblock", ns::BLOCKING) {
            let unblocked = items(payload);
            // An empty unblock lifts every block.
            if unblocked.is_empty() {
                self.blocking.blocked.clear();
            }
            for address in unblocked {
                self.blocking.blocked.remove(&address);
            }
        } else {
            return false;
        }
        self.publish_blocked();
        true
    }

    /// The address to block for a person as the UI names them: a room
    /// occupant by their real address when the room shows it, else by
    /// their address in the room.
    fn block_address(&self, user: &str) -> Result<String> {
        let jid = Jid::new(user.trim()).map_err(|_| anyhow!("not an address: {user}"))?;
        if let Some(nick) = jid.resource()
            && let Some(real) = self.occupant_jid(&jid.to_bare(), nick.as_str())
        {
            return Ok(real.to_string());
        }
        Ok(jid.to_string())
    }

    fn require_blocking(&self) -> Result<()> {
        if self.blocking.unsupported {
            bail!("your server does not support blocking people");
        }
        Ok(())
    }

    /// Blocks or unblocks someone; the server then drops what they send.
    pub(crate) async fn set_blocked(&mut self, user: &str, block: bool) -> Result<()> {
        self.require_blocking()?;
        // Unblock exactly what is listed, which may be a full address.
        let address = if !block && self.blocking.blocked.contains(user) {
            user.to_owned()
        } else {
            self.block_address(user)?
        };
        if address == self.own.to_string() {
            bail!("you cannot block yourself");
        }
        let payload = if block {
            block_element(&address, None)
        } else {
            unblock_element(&address)
        };
        let id = self.next_id("block");
        self.blocking.iqs.insert(
            id.clone(),
            BlockIq::Change {
                address,
                block,
                report: false,
            },
        );
        self.send(crate::iq_set(id, None, payload).into()).await
    }

    /// Reports a person, or a message by its sender, to the user's server,
    /// which blocks them too (XEP-0377 reports are part of a block).
    pub(crate) async fn report(&mut self, target: ReportTarget, text: &str) -> Result<()> {
        self.require_blocking()?;
        let (user, message) = match &target {
            ReportTarget::User(user) => (user.clone(), None),
            ReportTarget::Message {
                conversation,
                event_id,
            } => self.reported_message(conversation, event_id)?,
            ReportTarget::Room(_) => bail!("XMPP servers take reports about people, not rooms"),
        };
        let address = self.block_address(&user)?;
        // Strangers send spam; people the user added, abuse.
        let known = BareJid::new(&address).is_ok_and(|jid| self.roster.contains_key(&jid));
        let reason = if known {
            ReportReason::Abuse
        } else {
            ReportReason::Spam
        };
        let message = message.as_ref().map(|(by, id)| (by.as_str(), id.as_str()));
        let payload = block_element(
            &address,
            Some(Report {
                reason,
                text,
                message,
            }),
        );
        let id = self.next_id("block");
        self.blocking.iqs.insert(
            id.clone(),
            BlockIq::Change {
                address,
                block: true,
                report: true,
            },
        );
        self.send(crate::iq_set(id, None, payload).into()).await
    }

    /// Who sent a message to report, and the archive id it has when the
    /// room gave it one.
    fn reported_message(
        &self,
        conversation: &ConversationId,
        id: &str,
    ) -> Result<(String, Option<(String, String)>)> {
        let room = BareJid::new(&conversation.0)?;
        let message = self
            .timelines
            .get(&room, id)
            .ok_or_else(|| anyhow!("that message is no longer loaded"))?;
        if message.own {
            bail!("you cannot report your own message");
        }
        let group = self.rooms.contains_key(&room);
        let archived = group
            .then(|| self.timelines.reference(&room, id, true))
            .flatten()
            .map(|id| (room.to_string(), id));
        Ok((message.sender_id.clone(), archived))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_report_rides_on_the_block() {
        let block = block_element(
            "spammer@example.org",
            Some(Report {
                reason: ReportReason::Spam,
                text: " buy now ",
                message: Some(("room@muc.example.org", "abc")),
            }),
        );
        let item = block.get_child("item", ns::BLOCKING).unwrap();
        assert_eq!(item.attr("jid"), Some("spammer@example.org"));
        let report = item.get_child("report", NS_REPORTING).unwrap();
        assert_eq!(report.attr("reason"), Some("urn:xmpp:reporting:spam"));
        let sid = report.get_child("stanza-id", NS_SID).unwrap();
        assert_eq!(sid.attr("by"), Some("room@muc.example.org"));
        assert_eq!(
            report.get_child("text", NS_REPORTING).unwrap().text(),
            "buy now"
        );
        assert_eq!(items(&block), ["spammer@example.org"]);
    }

    #[test]
    fn a_plain_block_has_no_report() {
        let block = block_element("a@example.org", None);
        let item = block.get_child("item", ns::BLOCKING).unwrap();
        assert!(item.get_child("report", NS_REPORTING).is_none());
        let unblock = unblock_element("example.net");
        assert_eq!(items(&unblock), ["example.net"]);
    }
}
