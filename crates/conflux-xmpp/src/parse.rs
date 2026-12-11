//! Turning received `<message/>` stanzas into Conflux messages.
//!
//! Handles Message Carbons (XEP-0280) and MAM results (XEP-0313) by
//! unwrapping their forwarded payload, takes timestamps from Delayed
//! Delivery (XEP-0203), and derives stable ids from Unique and Stable Stanza
//! IDs (XEP-0359) so live copies, carbons and archive copies of one message
//! collapse into a single timeline entry. Also reads the notifications a
//! message can carry besides a body: chat states (XEP-0085), delivery
//! receipts (XEP-0184) and displayed markers (XEP-0333).

use conflux_core::{Message, MessageKind, MessageState, now_ms};
use tokio_xmpp::jid::BareJid;
use tokio_xmpp::parsers::carbons;
use tokio_xmpp::parsers::chatstates::ChatState;
use tokio_xmpp::parsers::delay::Delay;
use tokio_xmpp::parsers::displayed_markers::{Displayed, Markable};
use tokio_xmpp::parsers::forwarding::Forwarded;
use tokio_xmpp::parsers::mam;
use tokio_xmpp::parsers::message::{Message as XmppMessage, MessageType};
use tokio_xmpp::parsers::receipts;
use tokio_xmpp::parsers::stanza_id::{OriginId, StanzaId};

/// How a message reached us.
#[derive(Debug, PartialEq)]
pub enum Envelope {
    Live,
    /// Carbon copy of a message another of our resources received.
    CarbonReceived,
    /// Carbon copy of a message another of our resources sent.
    CarbonSent,
    /// Result of an archive query.
    Archive {
        query_id: Option<String>,
        result_id: String,
        /// The archive that sent the result: our own account or a MUC.
        archive: BareJid,
    },
}

/// A received stanza with any forwarding wrapper removed.
pub struct Unwrapped {
    pub envelope: Envelope,
    pub message: XmppMessage,
    /// Delay from the forwarding wrapper, if any.
    pub forwarded_delay: Option<Delay>,
}

/// Removes a carbons or MAM wrapper. Wrappers are only honoured when they
/// come from a JID allowed to send them: carbons from our own bare JID, MAM
/// results from our account or a joined room (checked by the caller via
/// `Envelope::Archive::archive`). Otherwise the stanza is treated as live.
pub fn unwrap(mut message: XmppMessage, own: &BareJid) -> Unwrapped {
    let from_bare = message.from.as_ref().map(|j| j.to_bare());
    let from_self = from_bare.as_ref().is_none_or(|b| b == own);

    if from_self {
        if let Ok(Some(received)) = message.extract_payload::<carbons::Received>() {
            return forwarded(Envelope::CarbonReceived, received.forwarded);
        }
        if let Ok(Some(sent)) = message.extract_payload::<carbons::Sent>() {
            return forwarded(Envelope::CarbonSent, sent.forwarded);
        }
    }
    if let Ok(Some(result)) = message.extract_payload::<mam::Result_>() {
        let archive = from_bare.unwrap_or_else(|| own.clone());
        return forwarded(
            Envelope::Archive {
                query_id: result.queryid.map(|q| q.0),
                result_id: result.id,
                archive,
            },
            result.forwarded,
        );
    }
    Unwrapped {
        envelope: Envelope::Live,
        message,
        forwarded_delay: None,
    }
}

fn forwarded(envelope: Envelope, forwarded: Forwarded) -> Unwrapped {
    Unwrapped {
        envelope,
        message: forwarded.message,
        forwarded_delay: forwarded.delay,
    }
}

/// A message ready for the timeline, with the conversation it belongs to.
#[derive(Debug, PartialEq)]
pub struct Parsed {
    pub conversation: BareJid,
    pub group: bool,
    pub message: Message,
}

/// What the parser needs to know about the session.
pub struct ParseContext<'a> {
    pub own: &'a BareJid,
    /// Our nickname in a joined room, `None` if the JID is not a joined room.
    pub room_nick: &'a dyn Fn(&BareJid) -> Option<String>,
    /// Roster name of a contact, if any.
    pub contact_name: &'a dyn Fn(&BareJid) -> Option<String>,
}

/// Converts an unwrapped stanza to a timeline message. Returns `None` for
/// stanzas without a body (chat states, receipts, subjects) and for kinds
/// Conflux does not show yet (MUC private messages, headlines, errors).
pub fn parse(unwrapped: Unwrapped, cx: &ParseContext<'_>) -> Option<Parsed> {
    let Unwrapped {
        envelope,
        mut message,
        forwarded_delay,
    } = unwrapped;
    let (_, body) = message.get_best_body_cloned(vec![])?;
    let from = message.from.clone();
    let to = message.to.clone();

    let delay = message
        .extract_payload::<Delay>()
        .ok()
        .flatten()
        .or(forwarded_delay);
    let timestamp_ms = delay
        .map(|d| d.stamp.0.timestamp_millis())
        .unwrap_or_else(now_ms);

    let origin_id = message
        .extract_payload::<OriginId>()
        .ok()
        .flatten()
        .map(|o| o.id);
    let mut stanza_ids = Vec::new();
    while let Ok(Some(sid)) = message.extract_payload::<StanzaId>() {
        stanza_ids.push(sid);
    }
    let archive_result_id = match &envelope {
        Envelope::Archive { result_id, .. } => Some(result_id.clone()),
        _ => None,
    };

    let (conversation, group, own, sender_id, sender_name) = match message.type_ {
        MessageType::Groupchat => {
            let from = from?;
            let room = from.to_bare();
            let nick = from.resource()?.to_string();
            let own_nick = (cx.room_nick)(&room);
            let own = own_nick.as_deref() == Some(nick.as_str());
            (room, true, own, from.to_string(), nick)
        }
        MessageType::Chat | MessageType::Normal => {
            let from_bare = from.as_ref().map(|j| j.to_bare());
            let outgoing =
                envelope == Envelope::CarbonSent || from_bare.as_ref().is_some_and(|b| b == cx.own);
            if outgoing {
                let peer = to?.to_bare();
                (peer, false, true, cx.own.to_string(), cx.own.to_string())
            } else {
                let peer = from_bare?;
                if (cx.room_nick)(&peer).is_some() {
                    // A MUC private message; not shown in the MVP.
                    return None;
                }
                let name = (cx.contact_name)(&peer).unwrap_or_else(|| peer.to_string());
                (peer.clone(), false, false, peer.to_string(), name)
            }
        }
        _ => return None,
    };

    // The archive that assigns stable ids: the room for MUC traffic, our own
    // account for one-to-one chats.
    let archive_jid = if group { &conversation } else { cx.own };
    let stanza_id = stanza_ids
        .into_iter()
        .find(|sid| sid.by.to_bare() == *archive_jid)
        .map(|sid| sid.id);
    let id = origin_id
        .or(stanza_id)
        .or(archive_result_id)
        .or_else(|| message.id.as_ref().map(|i| i.0.clone()))
        .unwrap_or_else(|| format!("local-{timestamp_ms}-{sender_id}"));

    Some(Parsed {
        conversation,
        group,
        message: Message {
            id,
            sender_id,
            sender_name,
            body,
            timestamp_ms,
            own,
            state: MessageState::Sent,
            kind: MessageKind::Text,
            encrypted: false,
            edited: false,
            reactions: Vec::new(),
            reply_to: None,
        },
    })
}

/// What a message says besides its body.
#[derive(Debug, Default, PartialEq)]
pub struct Signals {
    pub chat_state: Option<ChatState>,
    /// The sender asks for a delivery receipt.
    pub wants_receipt: bool,
    /// A delivery receipt for the message with this id.
    pub received: Option<String>,
    /// The sender asks for a displayed marker.
    pub markable: bool,
    /// Every message up to the one with this id was displayed.
    pub displayed: Option<String>,
}

pub fn signals(message: &XmppMessage) -> Signals {
    let mut signals = Signals::default();
    for payload in &message.payloads {
        if let Ok(state) = ChatState::try_from(payload.clone()) {
            signals.chat_state = Some(state);
        } else if receipts::Request::try_from(payload.clone()).is_ok() {
            signals.wants_receipt = true;
        } else if let Ok(received) = receipts::Received::try_from(payload.clone()) {
            signals.received = Some(received.id);
        } else if Markable::try_from(payload.clone()).is_ok() {
            signals.markable = true;
        } else if let Ok(displayed) = Displayed::try_from(payload.clone()) {
            signals.displayed = Some(displayed.id.0);
        }
    }
    signals
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio_xmpp::minidom::Element;

    fn own() -> BareJid {
        BareJid::new("me@example.org").unwrap()
    }

    fn stanza(xml: &str) -> XmppMessage {
        let elem: Element = xml.parse().unwrap();
        XmppMessage::try_from(elem).unwrap()
    }

    fn run(xml: &str) -> Option<Parsed> {
        let own = own();
        let room_nick =
            |jid: &BareJid| (jid.as_str() == "room@muc.example.org").then(|| "me".into());
        let contact_name =
            |jid: &BareJid| (jid.as_str() == "friend@example.org").then(|| "Friend".into());
        let cx = ParseContext {
            own: &own,
            room_nick: &room_nick,
            contact_name: &contact_name,
        };
        parse(unwrap(stanza(xml), &own), &cx)
    }

    #[test]
    fn plain_chat_message() {
        let parsed = run(
            "<message xmlns='jabber:client' type='chat' from='friend@example.org/phone' to='me@example.org' id='m1'>
               <body>hi</body>
             </message>",
        )
        .unwrap();
        assert_eq!(parsed.conversation.as_str(), "friend@example.org");
        assert!(!parsed.group);
        assert_eq!(parsed.message.body, "hi");
        assert_eq!(parsed.message.id, "m1");
        assert_eq!(parsed.message.sender_name, "Friend");
        assert!(!parsed.message.own);
    }

    #[test]
    fn origin_id_wins_and_delay_sets_time() {
        let parsed = run(
            "<message xmlns='jabber:client' type='chat' from='friend@example.org/a' id='m1'>
               <body>hi</body>
               <origin-id xmlns='urn:xmpp:sid:0' id='origin'/>
               <stanza-id xmlns='urn:xmpp:sid:0' id='sid' by='me@example.org'/>
               <delay xmlns='urn:xmpp:delay' stamp='2024-01-02T03:04:05Z'/>
             </message>",
        )
        .unwrap();
        assert_eq!(parsed.message.id, "origin");
        assert_eq!(parsed.message.timestamp_ms, 1_704_164_645_000);
    }

    #[test]
    fn stanza_id_only_trusted_from_archive() {
        let parsed = run(
            "<message xmlns='jabber:client' type='chat' from='friend@example.org/a' id='m1'>
               <body>hi</body>
               <stanza-id xmlns='urn:xmpp:sid:0' id='spoofed' by='friend@example.org'/>
               <stanza-id xmlns='urn:xmpp:sid:0' id='real' by='me@example.org'/>
             </message>",
        )
        .unwrap();
        assert_eq!(parsed.message.id, "real");
    }

    #[test]
    fn sent_carbon_goes_to_peer_conversation() {
        let parsed = run(
            "<message xmlns='jabber:client' from='me@example.org' to='me@example.org/conflux'>
               <sent xmlns='urn:xmpp:carbons:2'>
                 <forwarded xmlns='urn:xmpp:forward:0'>
                   <message xmlns='jabber:client' type='chat' from='me@example.org/laptop' to='friend@example.org' id='c1'>
                     <body>from my laptop</body>
                   </message>
                 </forwarded>
               </sent>
             </message>",
        )
        .unwrap();
        assert_eq!(parsed.conversation.as_str(), "friend@example.org");
        assert!(parsed.message.own);
        assert_eq!(parsed.message.body, "from my laptop");
    }

    #[test]
    fn carbon_from_stranger_is_ignored() {
        // A forged carbon from someone else must not inject a message
        // attributed to another contact.
        let parsed = run(
            "<message xmlns='jabber:client' from='mallory@evil.example' to='me@example.org/conflux'>
               <received xmlns='urn:xmpp:carbons:2'>
                 <forwarded xmlns='urn:xmpp:forward:0'>
                   <message xmlns='jabber:client' type='chat' from='friend@example.org/a' to='me@example.org'>
                     <body>forged</body>
                   </message>
                 </forwarded>
               </received>
             </message>",
        );
        assert!(parsed.is_none());
    }

    #[test]
    fn mam_result_uses_forwarded_delay_and_result_id() {
        let own = own();
        let unwrapped = unwrap(
            stanza(
                "<message xmlns='jabber:client' to='me@example.org/conflux'>
                   <result xmlns='urn:xmpp:mam:2' queryid='q1' id='arch-7'>
                     <forwarded xmlns='urn:xmpp:forward:0'>
                       <delay xmlns='urn:xmpp:delay' stamp='2024-01-02T03:04:05Z'/>
                       <message xmlns='jabber:client' type='chat' from='friend@example.org/a' to='me@example.org'>
                         <body>old</body>
                       </message>
                     </forwarded>
                   </result>
                 </message>",
            ),
            &own,
        );
        assert_eq!(
            unwrapped.envelope,
            Envelope::Archive {
                query_id: Some("q1".into()),
                result_id: "arch-7".into(),
                archive: own.clone(),
            }
        );
        let none = |_: &BareJid| None;
        let cx = ParseContext {
            own: &own,
            room_nick: &none,
            contact_name: &none,
        };
        let parsed = parse(unwrapped, &cx).unwrap();
        assert_eq!(parsed.message.id, "arch-7");
        assert_eq!(parsed.message.timestamp_ms, 1_704_164_645_000);
    }

    #[test]
    fn groupchat_marks_own_nick() {
        let parsed = run(
            "<message xmlns='jabber:client' type='groupchat' from='room@muc.example.org/me' id='g1'>
               <body>hello room</body>
             </message>",
        )
        .unwrap();
        assert!(parsed.group);
        assert!(parsed.message.own);
        assert_eq!(parsed.message.sender_name, "me");
        let other = run(
            "<message xmlns='jabber:client' type='groupchat' from='room@muc.example.org/alice'>
               <body>hi</body>
             </message>",
        )
        .unwrap();
        assert!(!other.message.own);
    }

    #[test]
    fn signals_are_read_from_payloads() {
        let message = stanza(
            "<message xmlns='jabber:client' type='chat' from='friend@example.org/a' id='m1'>
               <body>hi</body>
               <active xmlns='http://jabber.org/protocol/chatstates'/>
               <request xmlns='urn:xmpp:receipts'/>
               <markable xmlns='urn:xmpp:chat-markers:0'/>
             </message>",
        );
        assert_eq!(
            signals(&message),
            Signals {
                chat_state: Some(ChatState::Active),
                wants_receipt: true,
                markable: true,
                ..Default::default()
            }
        );
        let receipt = stanza(
            "<message xmlns='jabber:client' type='chat' from='friend@example.org/a'>
               <received xmlns='urn:xmpp:receipts' id='out-1'/>
               <displayed xmlns='urn:xmpp:chat-markers:0' id='out-2'/>
             </message>",
        );
        let found = signals(&receipt);
        assert_eq!(found.received.as_deref(), Some("out-1"));
        assert_eq!(found.displayed.as_deref(), Some("out-2"));
        assert_eq!(found.chat_state, None);
    }

    #[test]
    fn bodyless_and_private_messages_are_skipped() {
        assert!(
            run(
                "<message xmlns='jabber:client' type='chat' from='friend@example.org/a'>
                   <active xmlns='http://jabber.org/protocol/chatstates'/>
                 </message>"
            )
            .is_none()
        );
        assert!(
            run(
                "<message xmlns='jabber:client' type='chat' from='room@muc.example.org/alice'>
                   <body>psst</body>
                 </message>"
            )
            .is_none()
        );
    }
}
