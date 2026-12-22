//! Who read how far in a group chat (XEP-0333): the markers its members
//! send, and the user's own.
//!
//! In a room a marker goes to everyone, and names a message by the id the
//! room gave it. Anemo asks for them and sends them in private rooms only,
//! as other clients do: in a public one, strangers would learn when the
//! user is there, and every message would bring as many markers as there
//! are people.

use anemo_core::{ConversationId, Reader, TimelineEvent, now_ms};
use anyhow::Result;
use tokio_xmpp::jid::{BareJid, Jid};
use tokio_xmpp::parsers::delay::Delay;
use tokio_xmpp::parsers::displayed_markers::Displayed;
use tokio_xmpp::parsers::message::{Id as MessageId, Message as XmppMessage, MessageType};
use tokio_xmpp::parsers::stanza_id::StanzaId;

use crate::parse::{self, Unwrapped};
use crate::timeline::Author;
use crate::{Session, hint};

/// The id a room gave a message.
fn room_id(message: &XmppMessage, room: &BareJid) -> Option<String> {
    message
        .payloads
        .iter()
        .filter_map(|p| StanzaId::try_from(p.clone()).ok())
        .find(|id| id.by.to_bare() == *room)
        .map(|id| id.id)
}

impl Session {
    /// Whether to ask for markers in a conversation: not in a room open to
    /// strangers.
    pub(crate) fn wants_markers(&self, conversation: &BareJid) -> bool {
        self.rooms.get(conversation).is_none_or(|room| room.private)
    }

    /// Remembers a room's message whose sender asks for a marker, for when
    /// the user reads it.
    pub(crate) fn expect_marker(&mut self, message: &XmppMessage, room: &BareJid) {
        if let Some(id) = room_id(message, room) {
            self.unmarked.insert(room.clone(), id);
        }
    }

    /// Tells a room's members how far the user read.
    pub(crate) async fn mark_room_read(&mut self, room: &BareJid) -> Result<()> {
        let Some(id) = self.unmarked.remove(room) else {
            return Ok(());
        };
        if !self.rooms.get(room).is_some_and(|r| r.joined && r.private) {
            return Ok(());
        }
        let marker = XmppMessage::groupchat(Some(Jid::from(room.clone())))
            .with_payloads(vec![Displayed { id: MessageId(id) }.into(), hint("store")]);
        self.send(marker.into()).await
    }

    /// Takes in a marker sent to a room, live or from its archive.
    pub(crate) fn on_room_marker(&mut self, unwrapped: &Unwrapped) {
        let message = &unwrapped.message;
        if message.type_ != MessageType::Groupchat {
            return;
        }
        let Some(target) = parse::signals(message).displayed else {
            return;
        };
        let Some(from) = message.from.as_ref() else {
            return;
        };
        let conversation = from.to_bare();
        let (Some(room), Some(nick)) = (self.rooms.get(&conversation), from.resource()) else {
            return;
        };
        let occupant_id = parse::occupant_id(&message.payloads)
            .filter(|_| room.occupant_ids)
            .map(str::to_owned);
        let own = match (&occupant_id, &room.own_occupant_id) {
            (Some(id), Some(own)) => id == own,
            _ => nick.as_str() == room.nick,
        };
        if own {
            return;
        }
        let at = message
            .payloads
            .iter()
            .find_map(|p| Delay::try_from(p.clone()).ok())
            .or_else(|| unwrapped.forwarded_delay.clone())
            .map_or_else(now_ms, |delay| delay.stamp.0.timestamp_millis());
        let avatar = self
            .occupant_jid(&conversation, nick.as_str())
            .and_then(|jid| self.avatar_of(&jid));
        let reader = Reader {
            id: from.to_string(),
            name: nick.to_string(),
            avatar,
        };
        let author = Author {
            sender: from.to_string(),
            occupant_id,
        };
        let messages = self
            .timelines
            .read_up_to(&conversation, author, reader, target, at);
        if !messages.is_empty() {
            self.ctx.events.send(TimelineEvent::MessagesUpserted {
                conversation: ConversationId(conversation.to_string()),
                messages,
            });
        }
    }
}
