// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Turning received `<message/>` stanzas into Vireo messages.
//!
//! Handles Message Carbons (XEP-0280) and MAM results (XEP-0313) by
//! unwrapping their forwarded payload, takes timestamps from Delayed
//! Delivery (XEP-0203), and derives stable ids from Unique and Stable Stanza
//! IDs (XEP-0359) so live copies, carbons and archive copies of one message
//! collapse into a single timeline entry. Also reads the notifications a
//! message can carry besides a body: chat states (XEP-0085), delivery
//! receipts (XEP-0184) and displayed markers (XEP-0333).
//!
//! Some messages change an earlier one instead of adding to the timeline:
//! corrections (XEP-0308), retractions (XEP-0424) and reactions (XEP-0444).
//! Replies (XEP-0461) refer to their original and carry a quote as
//! fallback (XEP-0428), which is cut from the body. Messages may name the
//! thread they are in (XEP-0201).

use caelum_core::{
    Attachment, AttachmentKind, CallOutcome, CallRecord, Message, MessageKind, MessageState, now_ms,
};
use tokio_xmpp::jid::BareJid;
use tokio_xmpp::minidom::Element;
use tokio_xmpp::parsers::carbons;
use tokio_xmpp::parsers::chatstates::ChatState;
use tokio_xmpp::parsers::delay::Delay;
use tokio_xmpp::parsers::displayed_markers::{Displayed, Markable};
use tokio_xmpp::parsers::forwarding::Forwarded;
use tokio_xmpp::parsers::mam;
use tokio_xmpp::parsers::message::{Message as XmppMessage, MessageType};
use tokio_xmpp::parsers::message_correct::Replace;
use tokio_xmpp::parsers::oob::Oob;
use tokio_xmpp::parsers::reactions::Reactions;
use tokio_xmpp::parsers::receipts;
use tokio_xmpp::parsers::stanza_id::{OriginId, StanzaId};

use crate::calls::{self, CallSaid};
use crate::sharing::{self, Described, Received, Remote};
use crate::spoiler::Text;
use crate::stickers::{self, PackRef};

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

/// Message Retraction (XEP-0424).
pub const NS_RETRACT: &str = "urn:xmpp:message-retract:1";
/// The retraction namespace before version 0.4 of XEP-0424, wrapped in a
/// Message Fastening `<apply-to/>`.
pub const NS_RETRACT_0: &str = "urn:xmpp:message-retract:0";
pub const NS_FASTEN: &str = "urn:xmpp:fasten:0";
/// Message Moderation (XEP-0425): a moderator's retraction, and before
/// version 0.3, its Message Fastening form.
pub const NS_MODERATE: &str = "urn:xmpp:message-moderate:1";
pub const NS_MODERATE_0: &str = "urn:xmpp:message-moderate:0";
/// Anonymous unique occupant identifiers (XEP-0421).
pub const NS_OCCUPANT_ID: &str = "urn:xmpp:occupant-id:0";
/// Message Replies (XEP-0461).
pub const NS_REPLY: &str = "urn:xmpp:reply:0";
/// Fallback Indication (XEP-0428).
pub const NS_FALLBACK: &str = "urn:xmpp:fallback:0";

/// A message with the conversation it belongs to and what it does there.
#[derive(Clone, Debug, PartialEq)]
pub struct Parsed {
    pub conversation: BareJid,
    pub group: bool,
    /// The message itself. For an action on another message, its sender
    /// and time are those of the action, and its body is the new text of a
    /// correction.
    pub message: Message,
    pub action: Action,
    /// The stanza's `id` attribute: one-to-one chats and corrections refer
    /// to messages by it.
    pub stanza_id: Option<String>,
    /// The id the room's archive assigned (XEP-0359): group chat reactions,
    /// replies and retractions refer to messages by it.
    pub room_id: Option<String>,
    /// The id the archive that keeps the conversation assigned (XEP-0359):
    /// the room's in group chats, the account's otherwise. Displayed
    /// markers synced between the user's clients name it (XEP-0490).
    pub archive_id: Option<String>,
    /// The id the room gives the sender, the same whatever their nickname
    /// (XEP-0421). Only to be trusted where the room says it sets it.
    pub occupant_id: Option<String>,
    pub reply: Option<ReplyRef>,
    /// The id of the thread it is in (XEP-0201).
    pub thread: Option<String>,
    /// Where the attachment can be downloaded.
    pub media: Option<Remote>,
    /// What the message says of the file it shares, for an address that
    /// comes later.
    pub file: Option<Described>,
    /// The same of the files after the first, in the order of the
    /// message's.
    pub more: Vec<(Option<Remote>, Described)>,
    /// The pack of a sticker, if it names one.
    pub pack: Option<PackRef>,
    /// Whom it says it mentions; empty when it does not say.
    pub mentions: Vec<crate::mention::Target>,
}

impl Parsed {
    /// A message or action of the user's own, as sent from here.
    pub fn own(conversation: BareJid, group: bool, message: Message, action: Action) -> Self {
        Self {
            conversation,
            group,
            message,
            action,
            stanza_id: None,
            room_id: None,
            archive_id: None,
            occupant_id: None,
            reply: None,
            thread: None,
            media: None,
            file: None,
            more: Vec::new(),
            pack: None,
            mentions: Vec::new(),
        }
    }
}

/// What a message does.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    /// Adds a message to the timeline.
    New,
    /// Replaces the text of the sender's message `target` (XEP-0308).
    Correction { target: String },
    /// Deletes the sender's message `target` (XEP-0424).
    Retraction { target: String },
    /// The room deletes message `target`, by its room id, as a moderator
    /// asked (XEP-0425). The stanza's body is the reason, if one was given.
    Moderation { target: String },
    /// The sender's complete set of reactions to `target` (XEP-0444).
    Reactions { target: String, keys: Vec<String> },
    /// Says where the file is that the sender's message `target` shares
    /// (XEP-0447), of its files the one named `file`. For clients that do
    /// not know this, the stanza shares the file by itself.
    Source {
        target: String,
        file: Option<String>,
    },
    /// Says what became of the call `target` (XEP-0353).
    Call { target: String, said: CallSaid },
}

/// The message a reply answers (XEP-0461).
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ReplyRef {
    pub id: String,
    /// The quote the sender put in front of the reply, without `> `.
    pub quote: Option<String>,
}

/// What the parser needs to know about the session.
pub struct ParseContext<'a> {
    pub own: &'a BareJid,
    /// Our nickname in a joined room, `None` if the JID is not a joined room.
    pub room_nick: &'a dyn Fn(&BareJid) -> Option<String>,
    /// Roster name of a contact, if any.
    pub contact_name: &'a dyn Fn(&BareJid) -> Option<String>,
}

/// Converts an unwrapped stanza to a timeline message or an action on one.
/// Returns `None` for stanzas that are neither (chat states, receipts,
/// subjects) and for kinds Vireo does not show yet (
/// headlines, errors).
pub fn parse(unwrapped: Unwrapped, cx: &ParseContext<'_>) -> Option<Parsed> {
    let Unwrapped {
        envelope,
        mut message,
        forwarded_delay,
    } = unwrapped;
    let body = message.get_best_body_cloned(vec![]).map(|(_, b)| b);
    let called = calls::said(&message.payloads);
    let mut action = match &called {
        Some((_, CallSaid::Proposed { .. })) => Action::New,
        Some((id, said)) => Action::Call {
            target: id.clone(),
            said: *said,
        },
        None => action(&message.payloads),
    };
    let attached = match action {
        Action::New => sharing::attached(&message.payloads),
        _ => None,
    };
    // What an archive keeps of a deleted message (XEP-0424 §6).
    let tombstone = message
        .payloads
        .iter()
        .any(|p| p.is("retracted", NS_RETRACT));
    let body = match (&action, body) {
        (Action::Moderation { .. }, _) => moderation_reason(&message.payloads).unwrap_or_default(),
        (Action::Retraction { .. } | Action::Reactions { .. }, _) => String::new(),
        _ if tombstone || called.is_some() => String::new(),
        (_, Some(body)) => body,
        (_, None) if attached.is_some() || sharing::shares(&message.payloads) => String::new(),
        (_, None) => return None,
    };
    let (body, reply) = match reply(&message.payloads) {
        Some((id, ranges)) if action == Action::New => {
            let (body, quote) = cut_fallback(&body, &ranges);
            (body, Some(ReplyRef { id, quote }))
        }
        _ => (body, None),
    };
    // A file, described (XEP-0447) or shared by URL alone (XEP-0066), as
    // HTTP File Upload senders do: the body repeats the URL for clients
    // that cannot show the file.
    let mut shared = (action == Action::New)
        .then(|| {
            sharing::received(&message.payloads, &body).or_else(|| media(&message.payloads, &body))
        })
        .flatten();
    let pack = shared
        .as_mut()
        .and_then(|file| stickers::received(&message.payloads, file));
    let (body, media, attachment, file, more) = match shared {
        Some(file) => (
            file.caption,
            file.remote,
            Some(file.attachment),
            Some(file.described),
            file.more,
        ),
        None => (body, None, None, None, Vec::new()),
    };
    let more_files = more.iter().map(|file| file.attachment.clone()).collect();
    let (body, media, attachment) = match attached {
        Some((target, file, remote)) => {
            action = Action::Source { target, file };
            let attachment = attachment.unwrap_or_else(|| linked(&remote.url));
            (String::new(), Some(remote), Some(attachment))
        }
        None => (body, media, attachment),
    };
    // An action, "/me waves" (XEP-0245), shows as one. A correction keeps
    // the command, for the message it changes to tell.
    // Hidden text (XEP-0382) shows its hint only.
    let mut text = match action {
        Action::New if tombstone => Text {
            kind: MessageKind::Redacted,
            body: "Message deleted".to_owned(),
            formatted: None,
        },
        Action::New if let Some((_, CallSaid::Proposed { video })) = called => Text {
            kind: MessageKind::Call(CallRecord {
                video,
                outcome: CallOutcome::Unknown,
            }),
            body,
            formatted: None,
        },
        Action::New | Action::Correction { .. } => Text::received(&message.payloads, body),
        _ => Text {
            kind: MessageKind::Text,
            body,
            formatted: None,
        },
    };
    if text.kind == MessageKind::Emote && action != Action::New {
        text.kind = MessageKind::Text;
        text.body.insert_str(0, "/me ");
    }
    let mentions = crate::mention::targets(&message.payloads);
    let thread = message
        .thread
        .take()
        .map(|thread| thread.id.trim().to_owned())
        .filter(|id| !id.is_empty());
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
            let moderation = matches!(action, Action::Moderation { .. });
            match from.resource() {
                // Only the room itself moderates.
                Some(_) if moderation => return None,
                Some(nick) => {
                    let nick = nick.to_string();
                    let own_nick = (cx.room_nick)(&room);
                    let own = own_nick.as_deref() == Some(nick.as_str());
                    (room, true, own, from.to_string(), nick)
                }
                None if moderation => (
                    room.clone(),
                    true,
                    false,
                    room.to_string(),
                    room.to_string(),
                ),
                None => return None,
            }
        }
        MessageType::Chat | MessageType::Normal => {
            let from_bare = from.as_ref().map(|j| j.to_bare());
            let outgoing =
                envelope == Envelope::CarbonSent || from_bare.as_ref().is_some_and(|b| b == cx.own);
            // A private message with a room's occupant (XEP-0045 §7.5)
            // has a conversation of its own.
            let private = |jid: Option<&tokio_xmpp::jid::Jid>| {
                let jid = jid?;
                (cx.room_nick)(&jid.to_bare())?;
                crate::pm::key(&jid.clone().try_into_full().ok()?)
            };
            if outgoing {
                let peer = match private(to.as_ref()) {
                    Some(key) => key,
                    None => to?.to_bare(),
                };
                (peer, false, true, cx.own.to_string(), cx.own.to_string())
            } else if let Some(key) = private(from.as_ref()) {
                let from = from?;
                let nick = from.resource()?.to_string();
                (key, false, false, from.to_string(), nick)
            } else {
                let peer = from_bare?;
                if (cx.room_nick)(&peer).is_some() {
                    // From the room itself, not one of its occupants.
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
    let archive_id = stanza_id.clone().or(archive_result_id.clone());
    let room_id = if group { archive_id.clone() } else { None };
    let occupant_id = if group {
        occupant_id(&message.payloads).map(str::to_owned)
    } else {
        None
    };
    let attribute_id = message.id.as_ref().map(|i| i.0.clone());
    // What a call's other messages know it by.
    let call_id = called.map(|(id, _)| id).filter(|_| action == Action::New);
    let id = call_id
        .or(origin_id)
        .or(stanza_id)
        .or(archive_result_id)
        .or_else(|| attribute_id.clone())
        .unwrap_or_else(|| format!("local-{timestamp_ms}-{sender_id}"));

    Some(Parsed {
        conversation,
        group,
        action,
        stanza_id: attribute_id,
        room_id,
        archive_id,
        occupant_id,
        reply,
        thread,
        media,
        file,
        more: more
            .into_iter()
            .map(|file| (file.remote, file.described))
            .collect(),
        pack,
        mentions,
        message: Message {
            id,
            event_id: None,
            sender_id,
            sender_name,
            body: text.body,
            timestamp_ms,
            own,
            state: MessageState::Sent,
            kind: text.kind,
            encrypted: false,
            edited: false,
            reactions: Vec::new(),
            reply_to: None,
            attachment,
            more_files,
            thread: None,
            in_thread: None,
            sender_avatar: None,
            poll: None,
            location: None,
            formatted: text.formatted,
            read_by: Vec::new(),
        },
    })
}

/// What a text says and how: an action by its sender when it starts with
/// the /me command (XEP-0245), which is then cut, else plain text.
pub fn text_kind(body: String) -> (MessageKind, String) {
    match body.strip_prefix("/me ") {
        Some(action) if !action.trim().is_empty() => (MessageKind::Emote, action.to_owned()),
        _ => (MessageKind::Text, body),
    }
}

/// The file of a message whose body is just an out-of-band URL, or a
/// caption with that URL marked as standing in for the file (XEP-0428).
fn media(payloads: &[Element], body: &str) -> Option<Received> {
    let ranges = fallback_ranges(payloads, tokio_xmpp::parsers::ns::OOB);
    let (caption, link) = match &ranges[..] {
        [range] => {
            let link: String = body.chars().skip(range.0).take(range.1 - range.0).collect();
            (cut_fallback(body, &ranges).0, link)
        }
        _ => (String::new(), body.to_owned()),
    };
    let body = link.trim();
    // An encrypted file (XEP-0454) comes as a lone `aesgcm://` link in an
    // encrypted body, without OOB, which would reveal it.
    let url = if body.starts_with("aesgcm://") && !body.contains(char::is_whitespace) {
        body.to_owned()
    } else {
        let oob = payloads
            .iter()
            .find_map(|p| Oob::try_from(p.clone()).ok())?;
        let url = oob.url.trim().to_owned();
        if url != body || !(url.starts_with("https://") || url.starts_with("http://")) {
            return None;
        }
        url
    };
    Some(Received {
        caption,
        attachment: linked(&url),
        remote: Some(Remote::link(url)),
        described: Described::default(),
        more: Vec::new(),
    })
}

/// A file of which only the address is known.
fn linked(url: &str) -> Attachment {
    let name = name_in_url(url);
    let mime = caelum_core::media::guess_mime(&name);
    let kind = mime
        .as_deref()
        .map(AttachmentKind::from_mime)
        .unwrap_or(AttachmentKind::File);
    Attachment {
        kind,
        name,
        mime,
        ..Default::default()
    }
}

/// The file name a URL ends with.
pub fn name_in_url(url: &str) -> String {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    path.rsplit('/')
        .next()
        .filter(|n| !n.is_empty())
        .map(percent_decode)
        .unwrap_or_else(|| "file".to_owned())
}

/// Decodes `%XX` escapes in a URL path segment, keeping invalid ones.
pub fn percent_decode(segment: &str) -> String {
    let bytes = segment.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let Some(hex) = segment.get(i + 1..i + 3)
            && let Ok(byte) = u8::from_str_radix(hex, 16)
        {
            out.push(byte);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The element of a moderated retraction that holds its reason: the
/// `<retract/>` (XEP-0425 0.3) or the older `<moderated/>`.
fn moderation(payloads: &[Element]) -> Option<(&Element, String)> {
    payloads.iter().find_map(|payload| {
        let id = payload.attr("id")?.to_owned();
        if payload.is("retract", NS_RETRACT) && payload.has_child("moderated", NS_MODERATE) {
            return Some((payload, id));
        }
        if payload.is("apply-to", NS_FASTEN) {
            let moderated = payload.get_child("moderated", NS_MODERATE_0)?;
            return moderated
                .has_child("retract", NS_RETRACT_0)
                .then_some((moderated, id));
        }
        None
    })
}

/// Why a moderator deleted a message, if they said.
fn moderation_reason(payloads: &[Element]) -> Option<String> {
    let (element, _) = moderation(payloads)?;
    element
        .children()
        .find(|c| c.name() == "reason")
        .map(|r| r.text().trim().to_owned())
        .filter(|r| !r.is_empty())
}

fn action(payloads: &[Element]) -> Action {
    if let Some((_, target)) = moderation(payloads) {
        return Action::Moderation { target };
    }
    let mut action = Action::New;
    for payload in payloads {
        if payload.is("retract", NS_RETRACT)
            && let Some(id) = payload.attr("id")
        {
            // A retraction outranks anything else in the stanza.
            return Action::Retraction {
                target: id.to_owned(),
            };
        }
        if payload.is("apply-to", NS_FASTEN)
            && payload.has_child("retract", NS_RETRACT_0)
            && let Some(id) = payload.attr("id")
        {
            return Action::Retraction {
                target: id.to_owned(),
            };
        }
        if let Ok(reactions) = Reactions::try_from(payload.clone()) {
            action = Action::Reactions {
                target: reactions.id,
                keys: dedup(reactions.reactions.into_iter().map(|r| r.emoji)),
            };
        } else if let Ok(replace) = Replace::try_from(payload.clone())
            && action == Action::New
        {
            action = Action::Correction {
                target: replace.id.0,
            };
        }
    }
    action
}

/// Keeps the first of each repeated reaction (XEP-0444 §4.1).
fn dedup(keys: impl Iterator<Item = String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for key in keys {
        let key = key.trim().to_owned();
        if !key.is_empty() && !out.contains(&key) {
            out.push(key);
        }
    }
    out
}

/// The id a reply answers, and the body ranges (in code points) of its
/// quote fallback.
fn reply(payloads: &[Element]) -> Option<(String, Vec<(usize, usize)>)> {
    let id = payloads
        .iter()
        .find(|p| p.is("reply", NS_REPLY))?
        .attr("id")?
        .to_owned();
    Some((id, fallback_ranges(payloads, NS_REPLY)))
}

/// The ranges of the body, in code points, that stand in for the feature
/// `feature` (XEP-0428).
fn fallback_ranges(payloads: &[Element], feature: &str) -> Vec<(usize, usize)> {
    payloads
        .iter()
        .filter(|p| p.is("fallback", NS_FALLBACK) && p.attr("for") == Some(feature))
        .flat_map(|p| p.children().filter(|c| c.name() == "body"))
        .filter_map(|b| {
            let start = b.attr("start")?.parse().ok()?;
            let end = b.attr("end")?.parse().ok()?;
            (start < end).then_some((start, end))
        })
        .collect()
}

/// Removes the fallback ranges from a body. Returns the rest, trimmed, and
/// the removed quote without its `> ` markers.
pub fn cut_fallback(body: &str, ranges: &[(usize, usize)]) -> (String, Option<String>) {
    if ranges.is_empty() {
        return (body.to_owned(), None);
    }
    let mut kept = String::new();
    let mut cut = String::new();
    for (i, c) in body.chars().enumerate() {
        if ranges.iter().any(|&(start, end)| i >= start && i < end) {
            cut.push(c);
        } else {
            kept.push(c);
        }
    }
    let quote = cut
        .lines()
        .map(|line| {
            line.strip_prefix("> ")
                .or_else(|| line.strip_prefix('>'))
                .unwrap_or(line)
        })
        .collect::<Vec<_>>()
        .join("\n");
    let quote = quote.trim();
    (
        kept.trim().to_owned(),
        (!quote.is_empty()).then(|| quote.to_owned()),
    )
}

/// The id a room gives an occupant (XEP-0421).
pub fn occupant_id(payloads: &[Element]) -> Option<&str> {
    payloads
        .iter()
        .find(|p| p.is("occupant-id", NS_OCCUPANT_ID))
        .and_then(|p| p.attr("id"))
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
            "<message xmlns='jabber:client' from='me@example.org' to='me@example.org/vireo'>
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
            "<message xmlns='jabber:client' from='mallory@evil.example' to='me@example.org/vireo'>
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
                "<message xmlns='jabber:client' to='me@example.org/vireo'>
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
    fn corrections_retractions_and_reactions_are_actions() {
        let correction = run(
            "<message xmlns='jabber:client' type='chat' from='friend@example.org/a' id='m2'>
               <body>fixed</body>
               <replace xmlns='urn:xmpp:message-correct:0' id='m1'/>
             </message>",
        )
        .unwrap();
        assert_eq!(
            correction.action,
            Action::Correction {
                target: "m1".into()
            }
        );
        assert_eq!(correction.message.body, "fixed");

        let retraction = run(
            "<message xmlns='jabber:client' type='chat' from='friend@example.org/a' id='m3'>
               <body>This person attempted to retract a previous message</body>
               <retract xmlns='urn:xmpp:message-retract:1' id='m1'/>
               <fallback xmlns='urn:xmpp:fallback:0' for='urn:xmpp:message-retract:1'/>
             </message>",
        )
        .unwrap();
        assert_eq!(
            retraction.action,
            Action::Retraction {
                target: "m1".into()
            }
        );

        let reactions = run(
            "<message xmlns='jabber:client' type='groupchat' from='room@muc.example.org/alice' id='m4'>
               <reactions xmlns='urn:xmpp:reactions:0' id='sid-1'>
                 <reaction>👍</reaction><reaction>👍</reaction><reaction>🎉</reaction>
               </reactions>
             </message>",
        )
        .unwrap();
        assert_eq!(
            reactions.action,
            Action::Reactions {
                target: "sid-1".into(),
                keys: vec!["👍".into(), "🎉".into()],
            }
        );
        assert_eq!(reactions.message.sender_id, "room@muc.example.org/alice");
    }

    #[test]
    fn slash_me_is_an_action() {
        let parsed = run(
            "<message xmlns='jabber:client' type='chat' from='friend@example.org/phone' to='me@example.org' id='a1'>
               <body>/me sighs</body>
             </message>",
        )
        .unwrap();
        assert_eq!(parsed.message.kind, MessageKind::Emote);
        assert_eq!(parsed.message.body, "sighs");
        assert_eq!(text_kind("/meow".into()).0, MessageKind::Text);
        assert_eq!(text_kind("/me ".into()).0, MessageKind::Text);
    }

    #[test]
    fn hidden_messages_show_their_hint_only() {
        let parsed = run(
            "<message xmlns='jabber:client' type='chat' from='friend@example.org/phone' id='s1'>
               <body>> how does it end?\nthey win</body>
               <spoiler xmlns='urn:xmpp:spoiler:0'>the end</spoiler>
               <reply xmlns='urn:xmpp:reply:0' to='me@example.org' id='m1'/>
               <fallback xmlns='urn:xmpp:fallback:0' for='urn:xmpp:reply:0'>
                 <body start='0' end='19'/>
               </fallback>
             </message>",
        )
        .unwrap();
        assert_eq!(parsed.message.body, "the end ||they win||");
        assert_eq!(parsed.message.preview(), "the end\n[spoiler]");
    }

    #[test]
    fn reply_fallback_is_cut_from_the_body() {
        let parsed = run(
            "<message xmlns='jabber:client' type='chat' from='friend@example.org/a' id='m2'>
               <body>> Anna wrote:\n> lunch? 🍜\nsure</body>
               <reply xmlns='urn:xmpp:reply:0' to='me@example.org' id='m1'/>
               <fallback xmlns='urn:xmpp:fallback:0' for='urn:xmpp:reply:0'>
                 <body start='0' end='25'/>
               </fallback>
             </message>",
        )
        .unwrap();
        assert_eq!(parsed.message.body, "sure");
        assert_eq!(
            parsed.reply,
            Some(ReplyRef {
                id: "m1".into(),
                quote: Some("Anna wrote:\nlunch? 🍜".into()),
            })
        );
    }

    #[test]
    fn group_messages_keep_the_room_id() {
        let parsed = run(
            "<message xmlns='jabber:client' type='groupchat' from='room@muc.example.org/alice' id='a1'>
               <body>hi</body>
               <stanza-id xmlns='urn:xmpp:sid:0' id='sid-7' by='room@muc.example.org'/>
             </message>",
        )
        .unwrap();
        assert_eq!(parsed.room_id.as_deref(), Some("sid-7"));
        assert_eq!(parsed.stanza_id.as_deref(), Some("a1"));
        assert_eq!(parsed.message.id, "sid-7");
    }

    #[test]
    fn rooms_moderate_and_occupants_have_ids() {
        let parsed = run(
            "<message xmlns='jabber:client' type='groupchat' from='room@muc.example.org/alice' id='a1'>
               <body>hi</body>
               <occupant-id xmlns='urn:xmpp:occupant-id:0' id='occ-alice'/>
             </message>",
        )
        .unwrap();
        assert_eq!(parsed.occupant_id.as_deref(), Some("occ-alice"));

        // XEP-0425 0.3, from the room itself.
        let moderated = run(
            "<message xmlns='jabber:client' type='groupchat' from='room@muc.example.org' id='m2'>
               <retract xmlns='urn:xmpp:message-retract:1' id='sid-7'>
                 <moderated xmlns='urn:xmpp:message-moderate:1' by='room@muc.example.org/mod'/>
                 <reason>Spam</reason>
               </retract>
               <body>This message was removed by a moderator</body>
             </message>",
        )
        .unwrap();
        assert_eq!(
            moderated.action,
            Action::Moderation {
                target: "sid-7".into()
            }
        );
        assert_eq!(moderated.message.body, "Spam");
        assert_eq!(moderated.message.sender_id, "room@muc.example.org");
        assert!(!moderated.message.own);

        // The older Message Fastening form, without a reason.
        let fastened = run(
            "<message xmlns='jabber:client' type='groupchat' from='room@muc.example.org' id='m3'>
               <apply-to xmlns='urn:xmpp:fasten:0' id='sid-8'>
                 <moderated xmlns='urn:xmpp:message-moderate:0' by='room@muc.example.org/mod'>
                   <retract xmlns='urn:xmpp:message-retract:0'/>
                 </moderated>
               </apply-to>
             </message>",
        )
        .unwrap();
        assert_eq!(
            fastened.action,
            Action::Moderation {
                target: "sid-8".into()
            }
        );
        assert_eq!(fastened.message.body, "");

        // An occupant cannot speak for the room.
        assert_eq!(
            run(
                "<message xmlns='jabber:client' type='groupchat' from='room@muc.example.org/mallory' id='m4'>
                   <retract xmlns='urn:xmpp:message-retract:1' id='sid-7'>
                     <moderated xmlns='urn:xmpp:message-moderate:1' by='room@muc.example.org/mallory'/>
                   </retract>
                 </message>",
            ),
            None
        );

        // What an archive keeps of a deleted message.
        let tombstone = run(
            "<message xmlns='jabber:client' type='groupchat' from='room@muc.example.org/alice' id='a5'>
               <retracted xmlns='urn:xmpp:message-retract:1' stamp='2024-01-02T03:04:05Z'/>
               <stanza-id xmlns='urn:xmpp:sid:0' id='sid-9' by='room@muc.example.org'/>
             </message>",
        )
        .unwrap();
        assert_eq!(tombstone.action, Action::New);
        assert_eq!(tombstone.message.kind, MessageKind::Redacted);
    }

    #[test]
    fn shared_files_become_attachments() {
        let parsed = run(
            "<message xmlns='jabber:client' type='chat' from='friend@example.org/a' id='f1'>
               <body>https://upload.example.org/abc/My%20Cat.jpg</body>
               <x xmlns='jabber:x:oob'><url>https://upload.example.org/abc/My%20Cat.jpg</url></x>
             </message>",
        )
        .unwrap();
        let attachment = parsed.message.attachment.unwrap();
        assert_eq!(attachment.kind, AttachmentKind::Image);
        assert_eq!(attachment.name, "My Cat.jpg");
        assert_eq!(parsed.message.body, "");
        assert_eq!(
            parsed.media.as_ref().map(|m| m.url.as_str()),
            Some("https://upload.example.org/abc/My%20Cat.jpg")
        );
        // A link with other text is just a link.
        let link = run(
            "<message xmlns='jabber:client' type='chat' from='friend@example.org/a' id='f2'>
               <body>look: https://example.org/a.png</body>
               <x xmlns='jabber:x:oob'><url>https://example.org/a.png</url></x>
             </message>",
        )
        .unwrap();
        assert!(link.message.attachment.is_none());
        // Unless the link is said to stand in for the file.
        let captioned = run(
            "<message xmlns='jabber:client' type='chat' from='friend@example.org/a' id='f2'>
               <body>look: https://example.org/a.png</body>
               <x xmlns='jabber:x:oob'><url>https://example.org/a.png</url></x>
               <fallback xmlns='urn:xmpp:fallback:0' for='jabber:x:oob'><body start='6' end='31'/></fallback>
             </message>",
        )
        .unwrap();
        assert_eq!(captioned.message.body, "look:");
        assert_eq!(captioned.message.attachment.unwrap().name, "a.png");
        // An encrypted file needs no OOB.
        let encrypted = run(
            "<message xmlns='jabber:client' type='chat' from='friend@example.org/a' id='f3'>
               <body>aesgcm://upload.example.org/x/photo.png#00112233</body>
             </message>",
        )
        .unwrap();
        let attachment = encrypted.message.attachment.unwrap();
        assert_eq!(attachment.name, "photo.png");
        assert_eq!(attachment.kind, AttachmentKind::Image);
        assert_eq!(
            encrypted.media.as_ref().map(|m| m.url.as_str()),
            Some("aesgcm://upload.example.org/x/photo.png#00112233")
        );
    }

    #[test]
    fn bodyless_messages_are_skipped() {
        assert!(
            run(
                "<message xmlns='jabber:client' type='chat' from='friend@example.org/a'>
                   <active xmlns='http://jabber.org/protocol/chatstates'/>
                 </message>"
            )
            .is_none()
        );
        // A chat from the room itself is no one's.
        assert!(
            run(
                "<message xmlns='jabber:client' type='chat' from='room@muc.example.org'>
                   <body>psst</body>
                 </message>"
            )
            .is_none()
        );
    }

    #[test]
    fn private_messages_have_their_own_conversation() {
        let alice = tokio_xmpp::jid::FullJid::new("room@muc.example.org/alice").unwrap();
        let received = run(
            "<message xmlns='jabber:client' type='chat' from='room@muc.example.org/alice' id='p1'>
               <body>psst</body>
               <x xmlns='http://jabber.org/protocol/muc#user'/>
             </message>",
        )
        .unwrap();
        assert_eq!(received.conversation, crate::pm::key(&alice).unwrap());
        assert!(!received.group);
        assert!(!received.message.own);
        assert_eq!(received.message.sender_name, "alice");
        // Another of the user's clients sent one.
        let sent = run(
            "<message xmlns='jabber:client' from='me@example.org' to='me@example.org/vireo'>
               <sent xmlns='urn:xmpp:carbons:2'>
                 <forwarded xmlns='urn:xmpp:forward:0'>
                   <message xmlns='jabber:client' type='chat' from='me@example.org/laptop' to='room@muc.example.org/alice' id='p2'>
                     <body>hi there</body>
                   </message>
                 </forwarded>
               </sent>
             </message>",
        )
        .unwrap();
        assert_eq!(sent.conversation, received.conversation);
        assert!(sent.message.own);
    }
}
