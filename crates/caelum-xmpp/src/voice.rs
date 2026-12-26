// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Who may write in a moderated room (XEP-0045 §7.13, §8.6): a visitor
//! asks for voice, and the room passes that on to its moderators as a form,
//! which they return with their answer.

use anyhow::{Result, anyhow, bail};
use caelum_core::{BackendEvent, ConversationId, Voice};
use tokio_xmpp::jid::{BareJid, Jid};
use tokio_xmpp::minidom::Element;
use tokio_xmpp::parsers::data_forms::{DataForm, DataFormType, Field, FieldType};
use tokio_xmpp::parsers::message::{Message as XmppMessage, MessageType};
use tokio_xmpp::parsers::ns;

use crate::Session;
use crate::muc::Room;

const REQUEST: &str = "http://jabber.org/protocol/muc#request";
const ROLE: &str = "muc#role";
const NICK: &str = "muc#roomnick";
const ALLOW: &str = "muc#request_allow";

/// The form that asks for voice.
fn request() -> DataForm {
    let role = Field::new(ROLE, FieldType::ListSingle).with_value("participant");
    DataForm::new(DataFormType::Submit, REQUEST, vec![role])
}

/// Someone's request in a message from the room, by their nickname.
fn parse_request(message: &XmppMessage) -> Option<(String, DataForm)> {
    let form = message
        .payloads
        .iter()
        .filter(|p| p.is("x", ns::DATA_FORMS))
        .filter_map(|p| DataForm::try_from(p.clone()).ok())
        .find(|form| form.type_ == DataFormType::Form && form.form_type() == Some(REQUEST))?;
    let nick = form
        .fields
        .iter()
        .find(|f| f.var.as_deref() == Some(NICK))?
        .values
        .first()?
        .clone();
    Some((nick, form))
}

/// A request sent back with the answer to it.
fn answer(form: &DataForm, allow: bool) -> DataForm {
    let fields = form
        .fields
        .iter()
        .filter(|f| f.var.as_deref().is_some_and(|var| var != "FORM_TYPE"))
        .map(|f| {
            let mut field = f.clone();
            field.options.clear();
            field.label = None;
            field.desc = None;
            if field.var.as_deref() == Some(ALLOW) {
                field.values = vec![allow.to_string()];
            }
            field
        })
        .collect();
    DataForm::new(DataFormType::Submit, REQUEST, fields)
}

impl Room {
    /// Whether the user may write here.
    pub fn voice(&self) -> Voice {
        match (self.visitor, self.asked_to_write) {
            (false, _) => Voice::Granted,
            (true, false) => Voice::Missing,
            (true, true) => Voice::Asked,
        }
    }
}

impl Session {
    async fn send_form(&mut self, room: BareJid, form: DataForm) -> Result<()> {
        let mut message = XmppMessage::new(Some(Jid::from(room)));
        message.type_ = MessageType::Normal;
        message.payloads.push(Element::from(form));
        self.send(message.into()).await
    }

    /// Asks a room's moderators to let the user write.
    pub(crate) async fn ask_to_write(&mut self, jid: BareJid) -> Result<()> {
        let Some(room) = self.rooms.get_mut(&jid).filter(|r| r.joined) else {
            bail!("you are not in that room");
        };
        room.asked_to_write = true;
        self.send_details(&jid);
        self.send_form(jid, request()).await
    }

    /// Takes in a visitor's request; `true` if the message was one.
    pub(crate) fn on_ask_to_write(&mut self, message: &XmppMessage) -> bool {
        // Only the room itself passes them on.
        let Some(jid) = message
            .from
            .as_ref()
            .filter(|from| from.resource().is_none())
            .map(Jid::to_bare)
        else {
            return false;
        };
        let Some(room) = self.rooms.get_mut(&jid) else {
            return false;
        };
        let Some((nick, form)) = parse_request(message) else {
            return false;
        };
        let new = room.asking_to_write.insert(nick.clone(), form).is_none();
        if new {
            let name = self.room_conversation(&jid).name;
            self.ctx.events.send(BackendEvent::Done(format!(
                "{nick} asks to write in {name}. Answer in the room's member list."
            )));
        }
        self.members_changed(&jid);
        true
    }

    /// Answers a visitor's request, as a moderator.
    pub(crate) async fn answer_ask_to_write(
        &mut self,
        conversation: ConversationId,
        user: String,
        allow: bool,
    ) -> Result<()> {
        let (jid, nick) = self.occupant(&conversation, &user)?;
        let form = self
            .rooms
            .get_mut(&jid)
            .and_then(|room| room.asking_to_write.remove(&nick))
            .ok_or_else(|| anyhow!("{nick} no longer asks to write"))?;
        self.members_changed(&jid);
        self.send_form(jid, answer(&form, allow)).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_comes_back_with_the_answer() {
        let message: Element = "<message xmlns='jabber:client' from='room@muc.example.org'>
              <x xmlns='jabber:x:data' type='form'>
                <title>Voice request</title>
                <field var='FORM_TYPE' type='hidden'>
                  <value>http://jabber.org/protocol/muc#request</value>
                </field>
                <field var='muc#role' type='list-single' label='Requested role'>
                  <option label='Participant'><value>participant</value></option>
                  <value>participant</value>
                </field>
                <field var='muc#jid' type='jid-single'><value>ann@example.org/a</value></field>
                <field var='muc#roomnick' type='text-single'><value>ann</value></field>
                <field var='muc#request_allow' type='boolean'><value>false</value></field>
              </x>
            </message>"
            .parse()
            .unwrap();
        let (nick, form) = parse_request(&XmppMessage::try_from(message).unwrap()).unwrap();
        assert_eq!(nick, "ann");
        let answer = Element::from(answer(&form, true));
        assert_eq!(answer.attr("type"), Some("submit"));
        let values: Vec<(Option<&str>, String)> = answer
            .children()
            .map(|f| {
                let value = f.get_child("value", ns::DATA_FORMS);
                (f.attr("var"), value.map(|v| v.text()).unwrap_or_default())
            })
            .collect();
        assert_eq!(
            values,
            [
                (Some("FORM_TYPE"), REQUEST.to_owned()),
                (Some("muc#role"), "participant".to_owned()),
                (Some("muc#jid"), "ann@example.org/a".to_owned()),
                (Some("muc#roomnick"), "ann".to_owned()),
                (Some("muc#request_allow"), "true".to_owned()),
            ]
        );
    }
}
