// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Managing rooms and contacts: creating and configuring rooms
//! (XEP-0045 §10), inviting people to them, their subjects, and renaming
//! and removing contacts (RFC 6121 §2).

use anyhow::{Context as _, Result, anyhow, bail};
use caelum_core::{
    ConversationDetails, ConversationId, RoomEvent, SettingsField, SettingsForm, SettingsInput,
    SettingsOption,
};
use tokio_xmpp::jid::{BareJid, Jid};
use tokio_xmpp::minidom::Element;
use tokio_xmpp::minidom::rxml::xml_ncname;
use tokio_xmpp::parsers::data_forms::{DataForm, DataFormType, FieldType};
use tokio_xmpp::parsers::iq::Iq;
use tokio_xmpp::parsers::message::{Lang, Message as XmppMessage, MessageType};
use tokio_xmpp::parsers::muc::user::Affiliation;
use tokio_xmpp::parsers::ns;
use tokio_xmpp::parsers::roster::{Ask, Group, Item as RosterItem, Roster, Subscription};
use tokio_xmpp::parsers::stanza_error::StanzaError;

use crate::muc::{Creation, MucIq, Room, RoomChanges};
use crate::{Listed, Session, reason};

const NS_MUC_OWNER: &str = "http://jabber.org/protocol/muc#owner";
const NS_MUC_ADMIN: &str = "http://jabber.org/protocol/muc#admin";
/// Direct invitations (XEP-0249).
const NS_CONFERENCE: &str = "jabber:x:conference";
const ROOM_CONFIG: &str = "http://jabber.org/protocol/muc#roomconfig";

/// An address the user typed, which must name a person.
fn person(address: &str) -> Result<BareJid> {
    BareJid::new(address.trim())
        .ok()
        .filter(|jid| jid.node().is_some())
        .ok_or_else(|| anyhow!("enter an address like friend@example.org, not {address:?}"))
}

/// The local part for a new room: the name in lowercase letters, digits
/// and dashes, then `suffix`, so two rooms of one name do not meet.
pub fn room_localpart(name: &str, suffix: &str) -> String {
    let mut slug = String::new();
    for c in name.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_alphanumeric() {
            slug.push(c);
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
        if slug.len() >= 24 {
            break;
        }
    }
    let slug = slug.trim_end_matches('-');
    let slug = if slug.is_empty() { "group" } else { slug };
    format!("{slug}-{suffix}")
}

/// Six random lowercase letters and digits.
fn random_suffix() -> Result<String> {
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    let mut bytes = [0u8; 6];
    getrandom::fill(&mut bytes).map_err(|e| anyhow!("no randomness: {e}"))?;
    Ok(bytes
        .iter()
        .map(|b| ALPHABET[*b as usize % ALPHABET.len()] as char)
        .collect())
}

/// The configuration to submit: the room's form as it is, with `changes`
/// made to the fields it has. A server ignores fields it does not know,
/// but some refuse them, so only those it offered are sent.
pub fn configuration(form: &DataForm, changes: &RoomChanges) -> DataForm {
    let mut wanted: Vec<(&str, String)> = Vec::new();
    if let Some(name) = &changes.name {
        wanted.push(("muc#roomconfig_roomname", name.clone()));
    }
    if let Some(private) = changes.created {
        let flag = |on: bool| if on { "1" } else { "0" }.to_owned();
        wanted.extend([
            ("muc#roomconfig_persistentroom", flag(true)),
            ("muc#roomconfig_membersonly", flag(private)),
            ("muc#roomconfig_publicroom", flag(!private)),
            // Archives, under the names Prosody and ejabberd use.
            ("muc#roomconfig_enablearchiving", flag(true)),
            ("mam", flag(true)),
        ]);
        if private {
            // OMEMO needs every member's address (XEP-0384 §5.6).
            wanted.push(("muc#roomconfig_whois", "anyone".into()));
        }
    }
    let mut fields = Vec::new();
    for field in &form.fields {
        let Some(var) = field.var.as_deref() else {
            continue;
        };
        if field.type_ == FieldType::Fixed || var == "FORM_TYPE" {
            continue;
        }
        let mut field = field.clone();
        field.options.clear();
        field.label = None;
        field.desc = None;
        field.media.clear();
        field.validate = None;
        if let Some((_, value)) = wanted.iter().find(|(name, _)| *name == var) {
            field.values = vec![value.clone()];
        }
        if let Some((_, values)) = changes.fields.iter().find(|(name, _)| name == var) {
            field.values = values.clone();
        }
        fields.push(field);
    }
    DataForm::new(DataFormType::Submit, ROOM_CONFIG, fields)
}

fn is_on(value: Option<&String>) -> bool {
    matches!(value.map(String::as_str), Some("1" | "true"))
}

/// A configuration form as the UI shows it. The fields a server hides are
/// left out; `configuration` sends them back as they were.
fn settings_form(form: &DataForm) -> SettingsForm {
    let text = |text: &Option<String>| {
        text.as_ref()
            .map(|t| t.trim().to_owned())
            .filter(|t| !t.is_empty())
    };
    let fields = form.fields.iter().filter_map(|field| {
        let value = || field.values.first().cloned().unwrap_or_default();
        let options = || {
            field
                .options
                .iter()
                .map(|option| SettingsOption {
                    value: option.value.clone(),
                    label: text(&option.label).unwrap_or_else(|| option.value.clone()),
                })
                .collect()
        };
        let input = match field.type_ {
            FieldType::Hidden => return None,
            FieldType::Fixed => {
                let label = field.values.join("\n").trim().to_owned();
                return (!label.is_empty()).then(|| SettingsField {
                    name: field.var.clone().unwrap_or_default(),
                    label,
                    help: None,
                    input: SettingsInput::Note,
                });
            }
            FieldType::Boolean => SettingsInput::Switch(is_on(field.values.first())),
            FieldType::TextSingle | FieldType::JidSingle => SettingsInput::Text(value()),
            FieldType::TextPrivate => SettingsInput::Secret(value()),
            FieldType::TextMulti | FieldType::JidMulti => {
                SettingsInput::Lines(field.values.clone())
            }
            FieldType::ListSingle => SettingsInput::One {
                chosen: field.values.first().cloned(),
                options: options(),
            },
            FieldType::ListMulti => SettingsInput::Several {
                chosen: field.values.clone(),
                options: options(),
            },
        };
        let name = field.var.clone()?;
        Some(SettingsField {
            label: text(&field.label).unwrap_or_else(|| {
                let name = name.rsplit(['#', '_']).next().unwrap_or(&name);
                name.to_owned()
            }),
            help: text(&field.desc),
            input,
            name,
        })
    });
    SettingsForm {
        instructions: text(&form.instructions),
        fields: fields.collect(),
    }
}

/// The password a submitted configuration leaves the room with; `None` if
/// it does not say.
fn room_password(form: &DataForm) -> Option<Option<String>> {
    let values = |name: &str| {
        form.fields
            .iter()
            .find(|f| f.var.as_deref() == Some(name))
            .map(|f| f.values.first())
    };
    let secret = values("muc#roomconfig_roomsecret");
    let protected = match values("muc#roomconfig_passwordprotectedroom") {
        Some(protected) => is_on(protected),
        // Prosody only has the password, empty for none.
        None => secret?.is_some_and(|s| !s.is_empty()),
    };
    match (protected, secret) {
        (false, _) => Some(None),
        (true, Some(Some(secret))) if !secret.is_empty() => Some(Some(secret.clone())),
        (true, _) => None,
    }
}

impl Session {
    /// Asks for a room's configuration form, to show it.
    pub(crate) async fn fetch_settings_form(&mut self, room: BareJid) -> Result<()> {
        self.request_config_form(&room, None).await
    }

    /// Changes the settings the user changed in a room's form.
    pub(crate) async fn save_settings_form(
        &mut self,
        room: &BareJid,
        fields: Vec<(String, Vec<String>)>,
    ) -> Result<()> {
        let changes = RoomChanges {
            fields,
            ..Default::default()
        };
        self.configure_room(room, changes).await
    }

    /// Creates a room on the server's group chat service: joining creates
    /// it, and once the service confirms, it is configured and the people
    /// in `invite` are invited.
    pub(crate) async fn create_room(
        &mut self,
        name: &str,
        private: bool,
        invite: &[String],
    ) -> Result<()> {
        let name = name.trim();
        if name.is_empty() {
            bail!("give the group chat a name");
        }
        if self.muc.service.is_none() && self.discovering() {
            // Asked just after signing in: once the server said what it
            // offers.
            self.muc
                .waiting
                .push((name.to_owned(), private, invite.to_vec()));
            return Ok(());
        }
        let service = self
            .muc
            .service
            .clone()
            .ok_or_else(|| anyhow!("your server offers no group chats"))?;
        let mut invited = Vec::new();
        for address in invite.iter().filter(|a| !a.trim().is_empty()) {
            let jid = person(address)?;
            if jid != self.own && !invited.contains(&jid) {
                invited.push(jid);
            }
        }
        let jid = BareJid::new(&format!(
            "{}@{service}",
            room_localpart(name, &random_suffix()?)
        ))?;
        let nick = self.own.node().map(|n| n.to_string()).unwrap_or_default();
        let mut room = Room::new(nick);
        room.name = Some(name.to_owned());
        room.creating = Some(Creation {
            private,
            invite: invited,
        });
        log::info!("{}: creating {jid}", self.own);
        self.rooms.insert(jid.clone(), room);
        self.join_presence(&jid).await
    }

    /// Creates the rooms asked for while the server's services were still
    /// being looked for.
    pub(crate) async fn create_waiting_rooms(&mut self) -> Result<()> {
        for (name, private, invite) in std::mem::take(&mut self.muc.waiting) {
            if let Err(e) = self.create_room(&name, private, &invite).await {
                self.ctx
                    .events
                    .error(format!("Could not create {name}: {e:#}"));
            }
        }
        Ok(())
    }

    /// Asks for a room's configuration form, to change it.
    pub(crate) async fn configure_room(
        &mut self,
        room: &BareJid,
        changes: RoomChanges,
    ) -> Result<()> {
        self.request_config_form(room, Some(changes)).await
    }

    /// Asks for the form, to make `changes` to it, or else to show it.
    async fn request_config_form(
        &mut self,
        room: &BareJid,
        changes: Option<RoomChanges>,
    ) -> Result<()> {
        let id = self.next_id("room-config");
        let iq = Iq::Get {
            from: None,
            to: Some(Jid::from(room.clone())),
            id,
            payload: Element::builder("query", NS_MUC_OWNER).build(),
        };
        self.send_muc_iq(
            iq,
            MucIq::ConfigForm {
                room: room.clone(),
                changes,
            },
        )
        .await
    }

    pub(crate) async fn on_config_form(
        &mut self,
        room: BareJid,
        changes: Option<RoomChanges>,
        result: Result<Option<Element>, StanzaError>,
    ) -> Result<()> {
        let form = match &result {
            Ok(Some(query)) => query
                .get_child("x", ns::DATA_FORMS)
                .and_then(|x| DataForm::try_from(x.clone()).ok()),
            _ => None,
        };
        let Some(form) = form else {
            let why = match result {
                Err(e) => reason(&e),
                Ok(_) => "the room sent no settings".into(),
            };
            let Some(changes) = changes else {
                self.ctx.events.send(RoomEvent::SettingsForm {
                    conversation: ConversationId(room.to_string()),
                    result: Err(why),
                });
                return Ok(());
            };
            return self.configuration_failed(&room, changes.by_form(), why);
        };
        let Some(changes) = changes else {
            self.ctx.events.send(RoomEvent::SettingsForm {
                conversation: ConversationId(room.to_string()),
                result: Ok(settings_form(&form)),
            });
            return Ok(());
        };
        let submitted = configuration(&form, &changes);
        let password = room_password(&submitted);
        let id = self.next_id("room-configure");
        let iq = Iq::Set {
            from: None,
            to: Some(Jid::from(room.clone())),
            id,
            payload: Element::builder("query", NS_MUC_OWNER)
                .append(Element::from(submitted))
                .build(),
        };
        let kind = MucIq::Configured {
            room,
            from_form: changes.by_form(),
            password,
        };
        self.send_muc_iq(iq, kind).await
    }

    pub(crate) async fn on_configured(
        &mut self,
        room: BareJid,
        from_form: bool,
        password: Option<Option<String>>,
        result: Result<Option<Element>, StanzaError>,
    ) -> Result<()> {
        if let Err(e) = result {
            return self.configuration_failed(&room, from_form, reason(&e));
        }
        if from_form {
            self.ctx.events.send(RoomEvent::SettingsSaved {
                conversation: ConversationId(room.to_string()),
                result: Ok(()),
            });
        }
        // The user's devices need a new password to join again.
        if let Some(password) = password
            && let Some(r) = self.rooms.get_mut(&room)
            && r.password != password
        {
            r.password = password;
            let bookmarked = r.bookmarked;
            self.save_rooms();
            if bookmarked {
                self.publish_bookmark(&room, true).await?;
            }
        }
        // What the room is like now: its name, and whether it is private.
        self.request_room_info(&room).await?;
        if self.rooms.get(&room).is_some_and(|r| r.creating.is_some()) {
            self.room_created(&room).await?;
        }
        Ok(())
    }

    fn configuration_failed(&mut self, room: &BareJid, from_form: bool, why: String) -> Result<()> {
        if from_form {
            self.ctx.events.send(RoomEvent::SettingsSaved {
                conversation: ConversationId(room.to_string()),
                result: Err(why),
            });
            return Ok(());
        }
        let name = self
            .rooms
            .get_mut(room)
            .map(|r| {
                // A room that could not be set up is usable all the same.
                r.creating = None;
                r.name.clone().unwrap_or_else(|| room.to_string())
            })
            .unwrap_or_else(|| room.to_string());
        self.ctx
            .events
            .error(format!("Could not change the settings of {name}: {why}"));
        Ok(())
    }

    /// A room the user created is ready: open it and invite people.
    pub(crate) async fn room_created(&mut self, room: &BareJid) -> Result<()> {
        let Some(creation) = self.rooms.get_mut(room).and_then(|r| r.creating.take()) else {
            return Ok(());
        };
        self.ctx
            .events
            .send(RoomEvent::ConversationReady(ConversationId(
                room.to_string(),
            )));
        if creation.private
            && let Some(r) = self.rooms.get_mut(room)
        {
            // The room info that confirms it comes later; members join
            // meanwhile.
            r.members_only = true;
            r.affiliation = Affiliation::Owner;
        }
        for jid in creation.invite {
            self.invite_person(room, jid).await?;
        }
        Ok(())
    }

    /// Invites someone to a room the user is in.
    pub(crate) async fn invite_to_room(&mut self, room: &BareJid, address: &str) -> Result<()> {
        let jid = person(address)?;
        if jid == self.own {
            bail!("you are in the room already");
        }
        if !self.rooms.get(room).is_some_and(|r| r.joined) {
            bail!("join the room before inviting people to it");
        }
        self.invite_person(room, jid).await
    }

    /// Invites someone to a joined room: a members-only room first makes
    /// them a member when the user may, or else passes the invitation on
    /// itself (XEP-0045 §7.8.2), which can make them one; any other room
    /// they can join with a direct invitation (XEP-0249).
    async fn invite_person(&mut self, room: &BareJid, jid: BareJid) -> Result<()> {
        let Some(r) = self.rooms.get(room) else {
            return Ok(());
        };
        if r.members_only && r.is_admin() {
            let id = self.next_id("room-member");
            let iq = Iq::Set {
                from: None,
                to: Some(Jid::from(room.clone())),
                id,
                payload: Element::builder("query", NS_MUC_ADMIN)
                    .append(
                        Element::builder("item", NS_MUC_ADMIN)
                            .attr(xml_ncname!("affiliation").into(), "member")
                            .attr(xml_ncname!("jid").into(), jid.as_str())
                            .build(),
                    )
                    .build(),
            };
            return self
                .send_muc_iq(
                    iq,
                    MucIq::Membership {
                        room: room.clone(),
                        jid,
                    },
                )
                .await;
        }
        if r.members_only {
            let mut message = XmppMessage::new(Some(Jid::from(room.clone())));
            message.payloads.push(
                Element::builder("x", ns::MUC_USER)
                    .append(
                        Element::builder("invite", ns::MUC_USER)
                            .attr(xml_ncname!("to").into(), jid.as_str())
                            .build(),
                    )
                    .build(),
            );
            return self.send(message.into()).await;
        }
        self.send_direct_invitation(room, &jid).await
    }

    async fn send_direct_invitation(&mut self, room: &BareJid, jid: &BareJid) -> Result<()> {
        let mut x =
            Element::builder("x", NS_CONFERENCE).attr(xml_ncname!("jid").into(), room.as_str());
        if let Some(password) = self.rooms.get(room).and_then(|r| r.password.clone()) {
            x = x.attr(xml_ncname!("password").into(), password);
        }
        let mut message = XmppMessage::new(Some(Jid::from(jid.clone())));
        message.payloads.push(x.build());
        log::info!("{}: inviting {jid} to {room}", self.own);
        self.send(message.into()).await
    }

    pub(crate) async fn on_membership(
        &mut self,
        room: BareJid,
        jid: BareJid,
        result: Result<Option<Element>, StanzaError>,
    ) -> Result<()> {
        if let Err(e) = result {
            self.ctx.events.error(format!(
                "Could not make {jid} a member of {room}: {}",
                reason(&e)
            ));
            return Ok(());
        }
        let added = self
            .rooms
            .get_mut(&room)
            .is_some_and(|r| r.members.insert(jid.clone()));
        if added {
            self.member_joined(&room, &jid).await?;
        }
        self.send_direct_invitation(&room, &jid).await
    }

    /// Renames a room (its configuration) or a contact (the roster).
    pub(crate) async fn rename(&mut self, jid: &BareJid, name: &str) -> Result<()> {
        let name = name.trim();
        if name.is_empty() {
            bail!("enter a name");
        }
        if self.rooms.contains_key(jid) {
            let changes = RoomChanges {
                name: Some(name.to_owned()),
                ..Default::default()
            };
            return self.configure_room(jid, changes).await;
        }
        let mut listed = self.listed(jid)?;
        listed.name = Some(name.to_owned());
        self.list_contact(jid, listed).await
    }

    /// Puts a contact in one of the roster's groups, or takes them out.
    pub(crate) async fn set_group(&mut self, jid: &BareJid, group: String, on: bool) -> Result<()> {
        let group = group.trim().to_owned();
        if group.is_empty() {
            bail!("enter a name");
        }
        let mut listed = self.listed(jid)?;
        listed.groups.retain(|g| g.0 != group);
        if on {
            listed.groups.push(Group(group));
        }
        self.list_contact(jid, listed).await
    }

    fn listed(&self, jid: &BareJid) -> Result<Listed> {
        let listed = self.listed.get(jid).cloned();
        listed.with_context(|| format!("{jid} is not in your contacts"))
    }

    /// Changes how a contact is listed. The server tells every client of
    /// the account, this one too, which then shows it.
    async fn list_contact(&mut self, jid: &BareJid, listed: Listed) -> Result<()> {
        // For a change made before that: a roster set replaces the whole
        // item.
        self.listed.insert(jid.clone(), listed.clone());
        let item = RosterItem {
            jid: jid.clone(),
            name: listed.name,
            subscription: Subscription::None,
            ask: Ask::None,
            groups: listed.groups,
            approved: None,
        };
        let id = self.next_id("roster-set");
        let roster = Roster {
            ver: None,
            items: vec![item],
        };
        self.send(Iq::from_set(id, roster).into()).await
    }

    /// Closes a room for everyone, as its owner (XEP-0045 §10.9). The room
    /// then sends all of them away.
    pub(crate) async fn destroy_room(&mut self, jid: BareJid) -> Result<()> {
        let Some(room) = self.rooms.get_mut(&jid).filter(|r| r.joined) else {
            bail!("you are not in that room");
        };
        room.closing = true;
        let iq = Iq::Set {
            from: None,
            to: Some(Jid::from(jid.clone())),
            id: self.next_id("room-destroy"),
            payload: Element::builder("query", NS_MUC_OWNER)
                .append(Element::builder("destroy", NS_MUC_OWNER).build())
                .build(),
        };
        self.send_muc_iq(iq, MucIq::Destroy(jid)).await
    }

    pub(crate) fn on_destroyed(
        &mut self,
        jid: BareJid,
        result: Result<Option<Element>, StanzaError>,
    ) {
        if let Err(e) = result {
            if let Some(room) = self.rooms.get_mut(&jid) {
                room.closing = false;
            }
            let name = self.room_conversation(&jid).name;
            self.ctx
                .events
                .error(format!("Could not close {name}: {}", reason(&e)));
        }
    }

    /// Sets a room's subject; the room answers with it to everyone.
    pub(crate) async fn set_subject(&mut self, room: &BareJid, subject: &str) -> Result<()> {
        if !self.rooms.get(room).is_some_and(|r| r.joined) {
            bail!("join the room first");
        }
        let mut message = XmppMessage::new(Some(Jid::from(room.clone())));
        message.type_ = MessageType::Groupchat;
        message
            .subjects
            .insert(Lang(String::new()), subject.trim().to_owned());
        self.send(message.into()).await
    }

    /// Removes a contact from the roster, which also ends the presence
    /// subscriptions both ways (RFC 6121 §2.5).
    pub(crate) async fn remove_contact(&mut self, jid: &BareJid) -> Result<()> {
        if !self.subscriptions.contains_key(jid) {
            bail!("{jid} is not in your contacts");
        }
        let item = RosterItem {
            jid: jid.clone(),
            name: None,
            subscription: Subscription::Remove,
            ask: Ask::None,
            groups: vec![],
            approved: None,
        };
        let id = self.next_id("roster-remove");
        let roster = Roster {
            ver: None,
            items: vec![item],
        };
        self.send(Iq::from_set(id, roster).into()).await
    }

    /// Tells the UI what the user can see and change about an open
    /// conversation: a room's subject and rights, or a contact's.
    pub(crate) fn send_details(&self, jid: &BareJid) {
        if !self.open.contains(jid) {
            return;
        }
        let conversation = ConversationId(jid.to_string());
        let details = if let Some(room) = self.rooms.get(jid) {
            ConversationDetails {
                conversation,
                topic: room.subject.clone(),
                can_rename: room.joined && room.affiliation == Affiliation::Owner,
                can_set_topic: room.joined && room.moderator,
                can_set_avatar: room.joined && room.affiliation == Affiliation::Owner,
                can_invite: room.joined && (!room.members_only || room.is_admin()),
                can_remove: false,
                can_configure: room.joined && room.affiliation == Affiliation::Owner,
                can_destroy: room.joined && room.affiliation == Affiliation::Owner,
                nickname: room.joined.then(|| room.nick.clone()),
                voice: room.voice(),
                room: self.moderation_settings(jid),
            }
        } else {
            let contact = self.subscriptions.contains_key(jid);
            ConversationDetails {
                conversation,
                can_rename: contact,
                can_remove: contact,
                ..Default::default()
            }
        };
        self.ctx.events.send(RoomEvent::Details(details));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio_xmpp::parsers::data_forms::Field;

    #[test]
    fn room_addresses_come_from_the_name() {
        assert_eq!(room_localpart("Book Club!", "a1b2c3"), "book-club-a1b2c3");
        assert_eq!(room_localpart("  Ünïcode  ", "x"), "n-code-x");
        assert_eq!(room_localpart("…", "x"), "group-x");
        assert_eq!(
            room_localpart("a very long name for a little room indeed", "x"),
            "a-very-long-name-for-a-l-x"
        );
    }

    #[test]
    fn configuration_changes_only_offered_fields() {
        let form = DataForm::new(
            DataFormType::Form,
            ROOM_CONFIG,
            vec![
                Field::text_single("muc#roomconfig_roomname", "old"),
                Field::new("muc#roomconfig_membersonly", FieldType::Boolean).with_value("0"),
                Field::new("muc#roomconfig_whois", FieldType::ListSingle).with_value("moderators"),
                Field::new("muc#roomconfig_maxusers", FieldType::ListSingle).with_value("30"),
                Field::new("note", FieldType::Fixed),
            ],
        );
        let changes = RoomChanges {
            name: Some("Book club".into()),
            created: Some(true),
            fields: Vec::new(),
        };
        let submitted = configuration(&form, &changes);
        assert_eq!(submitted.type_, DataFormType::Submit);
        assert_eq!(submitted.form_type(), Some(ROOM_CONFIG));
        let value = |var: &str| {
            submitted
                .fields
                .iter()
                .find(|f| f.var.as_deref() == Some(var))
                .map(|f| f.values.clone())
        };
        assert_eq!(
            value("muc#roomconfig_roomname"),
            Some(vec!["Book club".into()])
        );
        assert_eq!(value("muc#roomconfig_membersonly"), Some(vec!["1".into()]));
        assert_eq!(value("muc#roomconfig_whois"), Some(vec!["anyone".into()]));
        assert_eq!(value("muc#roomconfig_maxusers"), Some(vec!["30".into()]));
        assert_eq!(value("muc#roomconfig_persistentroom"), None);
        assert_eq!(value("note"), None);
    }

    /// A form as ejabberd and Prosody send them, shortened.
    fn owner_form() -> DataForm {
        "<x xmlns='jabber:x:data' type='form'>\
         <instructions>Set the room up</instructions>\
         <field var='FORM_TYPE' type='hidden'>\
         <value>http://jabber.org/protocol/muc#roomconfig</value></field>\
         <field type='fixed'><value>Access</value></field>\
         <field var='muc#roomconfig_passwordprotectedroom' type='boolean' \
          label='Password required'><value>0</value></field>\
         <field var='muc#roomconfig_roomsecret' type='text-private' label='Password'>\
         <value/></field>\
         <field var='muc#roomconfig_whois' type='list-single' label='Who sees addresses'>\
         <desc>Encryption needs everyone to</desc><value>moderators</value>\
         <option label='Moderators'><value>moderators</value></option>\
         <option><value>anyone</value></option></field>\
         <field var='muc#roomconfig_roomadmins' type='jid-multi'>\
         <value>ana@example.org</value><value>bo@example.org</value></field>\
         </x>"
            .parse::<Element>()
            .unwrap()
            .try_into()
            .unwrap()
    }

    #[test]
    fn a_rooms_form_shows_as_settings() {
        let shown = settings_form(&owner_form());
        assert_eq!(shown.instructions.as_deref(), Some("Set the room up"));
        let [heading, protected, secret, whois, admins] = &shown.fields[..] else {
            panic!("{shown:?}");
        };
        assert_eq!(
            (heading.label.as_str(), &heading.input),
            ("Access", &SettingsInput::Note)
        );
        assert_eq!(protected.input, SettingsInput::Switch(false));
        assert_eq!(secret.input, SettingsInput::Secret(String::new()));
        assert!(whois.help.is_some());
        let SettingsInput::One { chosen, options } = &whois.input else {
            panic!("{whois:?}");
        };
        assert_eq!(chosen.as_deref(), Some("moderators"));
        let labels: Vec<&str> = options.iter().map(|o| o.label.as_str()).collect();
        assert_eq!(labels, ["Moderators", "anyone"]);
        assert_eq!(admins.label, "roomadmins");
        assert!(matches!(&admins.input, SettingsInput::Lines(lines) if lines.len() == 2));
    }

    #[test]
    fn changed_settings_go_back_with_the_rest_as_it_was() {
        let submit = |changes: &[(&str, &str)]| {
            let fields = changes
                .iter()
                .map(|(name, value)| {
                    let name = format!("muc#roomconfig_{name}");
                    (name, vec![(*value).to_owned()])
                })
                .collect();
            configuration(
                &owner_form(),
                &RoomChanges {
                    fields,
                    ..Default::default()
                },
            )
        };
        let form = submit(&[("whois", "anyone")]);
        let values: Vec<(&str, usize)> = form
            .fields
            .iter()
            .map(|f| (f.var.as_deref().unwrap(), f.values.len()))
            .collect();
        assert_eq!(values.len(), 5, "{values:?}");
        assert_eq!(values[4], ("muc#roomconfig_roomadmins", 2));
        assert_eq!(room_password(&form), Some(None));

        // A password goes in the bookmark, for the user's other devices.
        let on = ("passwordprotectedroom", "1");
        assert_eq!(room_password(&submit(&[on])), None, "a password is missing");
        assert_eq!(
            room_password(&submit(&[on, ("roomsecret", "sesame")])),
            Some(Some("sesame".into()))
        );
    }
}
