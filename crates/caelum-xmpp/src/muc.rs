// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Group chats (XEP-0045): what a room is like and who is in it,
//! invitations (XEP-0249 and mediated ones), leaving, and the rooms kept as
//! bookmarks on the server (XEP-0402), so every client of the account
//! joins the same rooms.

use std::collections::{HashMap, HashSet};

use anyhow::{Result, anyhow};
use caelum_core::{
    Conversation, ConversationId, ConversationKind, Invite, Member, Membership, NotifyLevel,
    RoomEvent, best_members,
};
use tokio_xmpp::jid::{BareJid, Jid};
use tokio_xmpp::minidom::Element;
use tokio_xmpp::minidom::rxml::xml_ncname;
use tokio_xmpp::parsers::bookmarks2::Conference;
use tokio_xmpp::parsers::data_forms::DataForm;
use tokio_xmpp::parsers::disco::{DiscoInfoQuery, DiscoInfoResult};
use tokio_xmpp::parsers::iq::Iq;
use tokio_xmpp::parsers::message::{Lang, Message as XmppMessage, MessageType};
use tokio_xmpp::parsers::muc::muc::{History, Muc};
use tokio_xmpp::parsers::muc::user::{Affiliation, MucUser, Role, Status as MucStatus};
use tokio_xmpp::parsers::ns;
use tokio_xmpp::parsers::presence::{Presence, Type as PresenceType};
use tokio_xmpp::parsers::stanza_error::{DefinedCondition, StanzaError};

use crate::legacy_bookmarks::{LegacyChanges, Place};
use crate::parse::occupant_id;
use crate::{Session, notify_sync};

/// Advertised so the server pushes bookmark changes (XEP-0163).
pub const BOOKMARKS_NOTIFY: &str = "urn:xmpp:bookmarks:1+notify";
/// Direct invitations (XEP-0249).
const NS_CONFERENCE: &str = "jabber:x:conference";
const NS_MUC_ADMIN: &str = "http://jabber.org/protocol/muc#admin";

pub struct Room {
    pub nick: String,
    pub joined: bool,
    /// Room discovery has established whether the room is private.
    pub info_ready: bool,
    pub unread: u64,
    /// How many of the unread messages say the user's nickname.
    pub mentions: u64,
    /// The user asked to join just now: the room opens once joined.
    pub asked: bool,
    /// The room's own name, from its service discovery.
    pub name: Option<String>,
    pub password: Option<String>,
    /// Members-only and showing everyone's address: OMEMO works here
    /// (XEP-0384 §5.6).
    pub private: bool,
    /// Occupants by nickname, with their address when the room shows it.
    pub occupants: HashMap<String, Option<BareJid>>,
    /// Occupants' ranks as power levels, by nickname (see `moderation`).
    pub powers: HashMap<String, i64>,
    /// Occupants who may only read, by nickname.
    pub visitors: HashSet<String>,
    /// Occupants' ids (XEP-0421), by nickname.
    pub ids: HashMap<String, String>,
    /// The people banned from the room, when the user is an admin.
    pub banned: Vec<BareJid>,
    /// Owners, admins and members, other than the user.
    pub members: HashSet<BareJid>,
    /// Saved in the user's bookmarks on the server.
    pub bookmarked: bool,
    /// What clients added to the bookmark, kept as it is but for the
    /// notification settings (see `notify_sync`).
    pub extensions: Vec<Element>,
    /// The user changed what notifies them here, and the bookmark does not
    /// say so yet.
    pub notify_changed: bool,
    /// Something else in the bookmark changed before the bookmarks came.
    pub republish: bool,
    /// The latest message's preview and time, for the conversation list.
    pub preview: Option<(String, i64)>,
    /// The user's affiliation with the room.
    pub affiliation: Affiliation,
    /// The user is a moderator, who may change the subject.
    pub moderator: bool,
    /// The user may only read, and whether they asked to write (see
    /// `voice`).
    pub visitor: bool,
    pub asked_to_write: bool,
    /// Others who ask to write, by nickname, when the user is a moderator.
    pub asking_to_write: HashMap<String, DataForm>,
    /// The user asked the room to close.
    pub closing: bool,
    /// Only those with voice may write.
    pub moderated: bool,
    /// Only members may join.
    pub members_only: bool,
    /// The room gives each occupant a stable id (XEP-0421).
    pub occupant_ids: bool,
    /// The user's own id there, from their presence.
    pub own_occupant_id: Option<String>,
    /// The Message Moderation namespace the room takes, if any (XEP-0425).
    pub moderate: Option<&'static str>,
    /// The room's subject: its topic.
    pub subject: Option<String>,
    /// The user is creating the room: set it up once the service made it.
    pub creating: Option<Creation>,
    /// The nickname the user asked to change to, until the room answers.
    pub renaming: Option<String>,
}

/// A room the user is creating, to configure and invite people to once
/// the service made it.
pub struct Creation {
    pub private: bool,
    pub invite: Vec<BareJid>,
}

/// Changes to a room's configuration.
#[derive(Default)]
pub struct RoomChanges {
    pub name: Option<String>,
    /// Set up a room just created: persistent, archived, and private
    /// (members only, showing addresses) or public (listed).
    pub created: Option<bool>,
    /// What the user changed in the room's own form, by field.
    pub fields: Vec<(String, Vec<String>)>,
}

impl RoomChanges {
    /// They come from the form, which shows what became of them.
    pub fn by_form(&self) -> bool {
        !self.fields.is_empty()
    }
}

impl Room {
    pub fn new(nick: String) -> Self {
        Self {
            nick,
            joined: false,
            info_ready: false,
            unread: 0,
            mentions: 0,
            asked: false,
            name: None,
            password: None,
            private: false,
            occupants: HashMap::new(),
            powers: HashMap::new(),
            visitors: HashSet::new(),
            ids: HashMap::new(),
            banned: Vec::new(),
            members: HashSet::new(),
            bookmarked: false,
            extensions: Vec::new(),
            notify_changed: false,
            republish: false,
            preview: None,
            affiliation: Affiliation::None,
            moderator: false,
            visitor: false,
            asked_to_write: false,
            asking_to_write: HashMap::new(),
            closing: false,
            moderated: false,
            members_only: false,
            occupant_ids: false,
            own_occupant_id: None,
            moderate: None,
            renaming: None,
            subject: None,
            creating: None,
        }
    }

    /// The user's rank in the room as a power level (see `moderation`).
    pub fn own_power(&self) -> i64 {
        let role = match self.moderator {
            true => Role::Moderator,
            false => Role::Participant,
        };
        crate::moderation::power(&self.affiliation, &role)
    }

    /// An occupant's rank as a power level, by nickname.
    pub fn power_of(&self, nick: &str) -> i64 {
        match nick == self.nick {
            true => self.own_power(),
            false => self.powers.get(nick).copied().unwrap_or(0),
        }
    }

    /// Whether someone of this rank may mention everyone at once: anyone
    /// among the members of a private room, and moderators elsewhere, where
    /// strangers could make everyone's phone ring.
    pub fn may_call_everyone(&self, power: i64) -> bool {
        self.private || power >= crate::moderation::MODERATOR
    }

    /// The user may make people members.
    pub fn is_admin(&self) -> bool {
        matches!(self.affiliation, Affiliation::Owner | Affiliation::Admin)
    }
}

/// A room as saved on this device, between sessions.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct SavedRoom {
    pub jid: String,
    pub nick: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub password: Option<String>,
    /// Published as a bookmark once: if the server's bookmarks lack it
    /// later, another client removed it.
    #[serde(default)]
    pub bookmarked: bool,
    #[serde(default)]
    pub notify_changed: bool,
}

/// An invitation to a room the user has not answered.
pub struct Invitation {
    pub inviter: BareJid,
    pub password: Option<String>,
    /// Sent through the room (XEP-0045 §7.8.2), which can carry a decline.
    pub mediated: bool,
}

/// A room-related IQ in flight.
pub enum MucIq {
    /// Service discovery of a joined room.
    Info(BareJid),
    /// One affiliation list of a room: owners, admins or members.
    Members(BareJid),
    /// The user's bookmarks.
    Bookmarks,
    /// A list of bookmarks older clients kept (see `legacy_bookmarks`).
    LegacyBookmarks,
    /// A list of bookmarks for older clients, to write changes to.
    LegacyList(Place),
    /// That list, written.
    LegacyWritten(Place),
    /// Publishing (with the item) or retracting one bookmark.
    Bookmark {
        room: BareJid,
        item: Option<Element>,
        with_options: bool,
    },
    /// A room's configuration form, to change and submit, or without
    /// changes to show.
    ConfigForm {
        room: BareJid,
        changes: Option<RoomChanges>,
    },
    /// A submitted room configuration, whether the user filled in the form,
    /// and the room's password after it, if it says.
    Configured {
        room: BareJid,
        from_form: bool,
        password: Option<Option<String>>,
    },
    /// Making someone a member of a room, to invite them once done.
    Membership { room: BareJid, jid: BareJid },
    /// Closing a room for everyone.
    Destroy(BareJid),
}

#[derive(Default)]
pub struct MucSession {
    pub iqs: HashMap<String, MucIq>,
    pub invitations: HashMap<BareJid, Invitation>,
    /// Whether the server keeps bookmarks; `None` until it answered in
    /// this stream.
    pub bookmarks: Option<bool>,
    /// The server's group chat service, where rooms are created.
    pub service: Option<BareJid>,
    /// Rooms to create once the service is known: name, whether private,
    /// and whom to invite.
    pub waiting: Vec<(String, bool, Vec<String>)>,
    /// Rooms the user was removed or banned from during this run: their
    /// bookmark, which may still arrive from before, does not join them
    /// again, but the user may.
    removed: HashSet<BareJid>,
    /// How many lists of older bookmarks are yet to come.
    pub legacy_waiting: u8,
    /// Whether the server gives older clients the bookmarks Vireo keeps;
    /// `None` until it answered.
    pub converts_bookmarks: Option<bool>,
    /// What older clients' bookmarks are yet to be told.
    pub legacy_changes: LegacyChanges,
}

impl MucSession {
    /// Whether the user was removed from a room during this run.
    pub fn was_removed(&self, room: &BareJid) -> bool {
        self.removed.contains(room)
    }
}

/// One bookmark, as kept on the server.
#[derive(Debug, PartialEq)]
pub struct Bookmark {
    pub room: BareJid,
    pub name: Option<String>,
    pub nick: Option<String>,
    pub password: Option<String>,
    pub autojoin: bool,
    pub extensions: Vec<Element>,
}

impl Bookmark {
    fn parse(item: &Element) -> Option<Self> {
        let room = BareJid::new(item.attr("id")?).ok()?;
        let conference = item
            .get_child("conference", ns::BOOKMARKS2)
            .and_then(|c| Conference::try_from(c.clone()).ok())?;
        Some(Self {
            room,
            name: conference.name.filter(|n| !n.is_empty()),
            nick: conference.nick.map(|n| n.to_string()),
            password: conference.password,
            autojoin: conference.autojoin,
            extensions: conference
                .extensions
                .map(|e| e.payloads)
                .unwrap_or_default(),
        })
    }
}

/// The bookmarks in a pubsub `<items/>` result or event.
pub fn parse_bookmarks(items: &Element, ns: &str) -> Vec<Bookmark> {
    items
        .children()
        .filter(|c| c.is("item", ns))
        .filter_map(Bookmark::parse)
        .collect()
}

/// The rooms a bookmarks event retracted.
fn parse_retracted(items: &Element) -> Vec<BareJid> {
    items
        .children()
        .filter(|c| c.is("retract", ns::PUBSUB_EVENT))
        .filter_map(|c| BareJid::new(c.attr("id")?).ok())
        .collect()
}

fn conference_element(room: &Room) -> Element {
    let mut conference =
        Element::builder("conference", ns::BOOKMARKS2).attr(xml_ncname!("autojoin").into(), "true");
    if let Some(name) = &room.name {
        conference = conference.attr(xml_ncname!("name").into(), name.as_str());
    }
    conference = conference.append(
        Element::builder("nick", ns::BOOKMARKS2)
            .append(room.nick.as_str())
            .build(),
    );
    if let Some(password) = &room.password {
        conference = conference.append(
            Element::builder("password", ns::BOOKMARKS2)
                .append(password.as_str())
                .build(),
        );
    }
    if !room.extensions.is_empty() {
        conference = conference.append(
            Element::builder("extensions", ns::BOOKMARKS2)
                .append_all(room.extensions.iter().cloned())
                .build(),
        );
    }
    conference.build()
}

/// Publishes one bookmark; the options keep the node private and every
/// bookmark in it (XEP-0402 §3).
fn publish_request(room: &BareJid, conference: Element, with_options: bool) -> Element {
    let mut pubsub = Element::builder("pubsub", ns::PUBSUB).append(
        Element::builder("publish", ns::PUBSUB)
            .attr(xml_ncname!("node").into(), ns::BOOKMARKS2)
            .append(
                Element::builder("item", ns::PUBSUB)
                    .attr(xml_ncname!("id").into(), room.as_str())
                    .append(conference)
                    .build(),
            )
            .build(),
    );
    if with_options {
        let field = |var: &str, value: &str| {
            let mut field =
                Element::builder("field", ns::DATA_FORMS).attr(xml_ncname!("var").into(), var);
            if var == "FORM_TYPE" {
                field = field.attr(xml_ncname!("type").into(), "hidden");
            }
            field
                .append(
                    Element::builder("value", ns::DATA_FORMS)
                        .append(value)
                        .build(),
                )
                .build()
        };
        pubsub = pubsub.append(
            Element::builder("publish-options", ns::PUBSUB)
                .append(
                    Element::builder("x", ns::DATA_FORMS)
                        .attr(xml_ncname!("type").into(), "submit")
                        .append(field(
                            "FORM_TYPE",
                            "http://jabber.org/protocol/pubsub#publish-options",
                        ))
                        .append(field("pubsub#persist_items", "true"))
                        .append(field("pubsub#max_items", "max"))
                        .append(field("pubsub#send_last_published_item", "never"))
                        .append(field("pubsub#access_model", "whitelist"))
                        .build(),
                )
                .build(),
        );
    }
    pubsub.build()
}

/// The notification level a bookmark says.
fn published_level(conference: &Element) -> NotifyLevel {
    let extensions: Vec<Element> = conference
        .get_child("extensions", ns::BOOKMARKS2)
        .map(|e| e.children().cloned().collect())
        .unwrap_or_default();
    notify_sync::read(&extensions, crate::CLIENT_TYPE).unwrap_or_default()
}

fn retract_request(room: &BareJid) -> Element {
    Element::builder("pubsub", ns::PUBSUB)
        .append(
            Element::builder("retract", ns::PUBSUB)
                .attr(xml_ncname!("node").into(), ns::BOOKMARKS2)
                .attr(xml_ncname!("notify").into(), "true")
                .append(
                    Element::builder("item", ns::PUBSUB)
                        .attr(xml_ncname!("id").into(), room.as_str())
                        .build(),
                )
                .build(),
        )
        .build()
}

fn affiliation_request(affiliation: &str) -> Element {
    Element::builder("query", NS_MUC_ADMIN)
        .append(
            Element::builder("item", NS_MUC_ADMIN)
                .attr(xml_ncname!("affiliation").into(), affiliation)
                .build(),
        )
        .build()
}

/// The addresses in an affiliation list.
pub fn parse_affiliations(query: &Element) -> Vec<BareJid> {
    query
        .children()
        .filter(|c| c.is("item", NS_MUC_ADMIN))
        .filter_map(|item| Jid::new(item.attr("jid")?).ok())
        .map(|jid| jid.to_bare())
        .collect()
}

/// What a `<x xmlns='…muc#user'/>` says about an occupant: their address,
/// when the room shows it, and whether they belong to the room.
fn occupant_item(payloads: &[Element]) -> (Option<BareJid>, Option<bool>) {
    let Some(item) = payloads
        .iter()
        .filter(|p| p.is("x", ns::MUC_USER))
        .find_map(|x| x.get_child("item", ns::MUC_USER))
    else {
        return (None, None);
    };
    let jid = item
        .attr("jid")
        .and_then(|j| Jid::new(j).ok())
        .map(|j| j.to_bare());
    let member = item
        .attr("affiliation")
        .map(|a| matches!(a, "owner" | "admin" | "member"));
    (jid, member)
}

/// What the owner said as they closed a room (XEP-0045 §10.9), if they did.
fn closed(payloads: &[Element]) -> Option<String> {
    let destroy = payloads
        .iter()
        .filter(|p| p.is("x", ns::MUC_USER))
        .find_map(|x| x.get_child("destroy", ns::MUC_USER))?;
    let reason = destroy
        .get_child("reason", ns::MUC_USER)
        .map(|r| r.text().trim().to_owned())
        .filter(|r| !r.is_empty())
        .map(|r| format!(": {r}"))
        .unwrap_or_default();
    let instead = destroy
        .attr("jid")
        .filter(|jid| !jid.is_empty())
        .map(|jid| format!(" (now at {jid})"))
        .unwrap_or_default();
    Some(format!("{instead}{reason}"))
}

/// Why a room did not let the user in (XEP-0045 §7.2), for the user.
fn join_refusal(error: &StanzaError) -> String {
    let said = error
        .texts
        .values()
        .next()
        .map(|t| format!(" ({t})"))
        .unwrap_or_default();
    let why = match error.defined_condition {
        DefinedCondition::Forbidden => "you are banned from it",
        DefinedCondition::RegistrationRequired => "only its members may join",
        DefinedCondition::NotAuthorized => "it needs a password",
        DefinedCondition::Conflict => "someone there has your nickname",
        DefinedCondition::ServiceUnavailable => "it is full",
        DefinedCondition::ItemNotFound => "it does not exist",
        DefinedCondition::NotAllowed => "it cannot be created",
        _ => return format!(": {:?}{said}", error.defined_condition),
    };
    format!(": {why}{said}")
}

/// The `<x xmlns='…muc#user'/>` in a stanza's payloads.
/// Why a room refused a nickname, for the user.
fn nickname_refusal(error: &StanzaError) -> String {
    match error.defined_condition {
        DefinedCondition::Conflict => ": someone there has that nickname".into(),
        DefinedCondition::NotAcceptable => ": the room keeps that nickname for someone".into(),
        DefinedCondition::NotAllowed | DefinedCondition::Forbidden => {
            ": the room does not let you change it".into()
        }
        _ => format!(": {}", crate::reason(error)),
    }
}

pub fn muc_user(payloads: &[Element]) -> Option<MucUser> {
    payloads
        .iter()
        .filter(|p| p.is("x", ns::MUC_USER))
        .find_map(|p| MucUser::try_from(p.clone()).ok())
}

/// The sender's address in a room message, when the message says
/// (as archives of non-anonymous rooms do).
pub fn message_real_jid(message: &XmppMessage) -> Option<BareJid> {
    occupant_item(&message.payloads).0
}

/// An invitation in a message, with the room it is to.
fn parse_invitation(message: &XmppMessage) -> Option<(BareJid, Invitation)> {
    let from = message.from.as_ref()?;
    if let Some(x) = message.payloads.iter().find(|p| p.is("x", NS_CONFERENCE)) {
        let room = BareJid::new(x.attr("jid")?).ok()?;
        return Some((
            room,
            Invitation {
                inviter: from.to_bare(),
                password: x.attr("password").map(str::to_owned),
                mediated: false,
            },
        ));
    }
    let user = message
        .payloads
        .iter()
        .filter(|p| p.is("x", ns::MUC_USER))
        .find_map(|p| MucUser::try_from(p.clone()).ok())?;
    let inviter = user.invite?.from?.to_bare();
    let password = message
        .payloads
        .iter()
        .filter(|p| p.is("x", ns::MUC_USER))
        .find_map(|x| x.get_child("password", ns::MUC_USER))
        .map(|p| p.text());
    Some((
        from.to_bare(),
        Invitation {
            inviter,
            password,
            mediated: true,
        },
    ))
}

impl Session {
    /// A room as a conversation in the list.
    pub(crate) fn room_conversation(&self, jid: &BareJid) -> Conversation {
        let room = self.rooms.get(jid);
        let name = room
            .and_then(|r| r.name.clone())
            .or_else(|| jid.node().map(|n| n.to_string()))
            .unwrap_or_else(|| jid.to_string());
        let mut conversation = Conversation::new(jid.as_str(), name, ConversationKind::Group);
        conversation.encrypted = self.encryption_enabled(jid);
        conversation.unread = room.map_or(0, |r| r.unread);
        conversation.mentions = room.map_or(0, |r| r.mentions);
        conversation.notify = self.notify_level(jid);
        conversation.avatar = self.avatar_of(jid);
        if let Some((preview, at)) = room.and_then(|r| r.preview.clone()) {
            conversation.last_message = Some(preview);
            conversation.last_activity_ms = Some(at);
        }
        if room.is_none()
            && let Some(invitation) = self.muc.invitations.get(jid)
        {
            conversation.invite = Some(Invite {
                inviter: Some(self.contact_name(&invitation.inviter)),
                inviter_address: Some(invitation.inviter.to_string()),
            });
        }
        conversation
    }

    /// Answers `FindMembers` with the room's occupants other than the user,
    /// by nickname, and with everyone at once, if the user may.
    pub(crate) fn find_members(&self, conversation: ConversationId, query: String) {
        let members = BareJid::new(&conversation.0)
            .ok()
            .and_then(|jid| Some((self.rooms.get(&jid)?, jid)))
            .map(|(room, jid)| {
                room.occupants
                    .keys()
                    .filter(|nick| **nick != room.nick)
                    .map(|nick| Member::new(format!("{jid}/{nick}"), nick.clone()))
                    .chain(
                        room.may_call_everyone(room.own_power())
                            .then(Member::everyone),
                    )
                    .collect()
            })
            .unwrap_or_default();
        self.ctx.events.send(RoomEvent::MemberMatches {
            conversation,
            members: best_members(members, &query),
            query,
        });
    }

    /// Answers `ListMembers` with the room's occupants, the user first,
    /// then by nickname.
    pub(crate) fn list_members(&self, conversation: ConversationId) {
        let mut members: Vec<Member> = BareJid::new(&conversation.0)
            .ok()
            .and_then(|jid| Some((self.rooms.get(&jid)?, jid)))
            .map(|(room, jid)| {
                let own_power = room.own_power();
                // The user's own presence is not kept with the others'.
                let own = room.joined.then_some(&room.nick);
                room.occupants
                    .keys()
                    .filter(|nick| Some(*nick) != own)
                    .chain(own)
                    .map(|nick| match Some(nick) == own {
                        // By the account's address, as the UI knows the user.
                        true => Member {
                            power: own_power,
                            ..Member::new(self.own.to_string(), nick.clone())
                        },
                        false => Member {
                            power: room.powers.get(nick).copied().unwrap_or(0),
                            only_reads: room.visitors.contains(nick),
                            membership: match room.asking_to_write.contains_key(nick) {
                                true => Membership::AsksToWrite,
                                false => Membership::Joined,
                            },
                            ..Member::new(format!("{jid}/{nick}"), nick.clone())
                        },
                    })
                    .collect()
            })
            .unwrap_or_default();
        let own = BareJid::new(&conversation.0)
            .ok()
            .and_then(|jid| self.rooms.get(&jid))
            .map(|room| room.nick.clone());
        members.sort_by_key(|m| {
            (
                m.membership != Membership::AsksToWrite,
                Some(&m.name) != own.as_ref(),
                m.name.to_lowercase(),
            )
        });
        if let Ok(room) = BareJid::new(&conversation.0) {
            members.extend(self.banned_members(&room));
        }
        self.ctx.events.send(RoomEvent::Members {
            conversation,
            members,
        });
    }

    pub(crate) fn update_room(&self, jid: &BareJid) {
        self.ctx
            .events
            .send(RoomEvent::ConversationUpserted(self.room_conversation(jid)));
    }

    /// The rooms and invitations in the conversation list.
    pub(crate) fn room_conversations(&self) -> Vec<Conversation> {
        self.rooms
            .keys()
            .chain(
                self.muc
                    .invitations
                    .keys()
                    .filter(|jid| !self.rooms.contains_key(*jid)),
            )
            .map(|jid| self.room_conversation(jid))
            .collect()
    }

    pub(crate) fn is_invitation(&self, jid: &BareJid) -> bool {
        !self.rooms.contains_key(jid) && self.muc.invitations.contains_key(jid)
    }

    /// The real address of a room occupant, by nickname.
    pub(crate) fn occupant_jid(&self, room: &BareJid, nick: &str) -> Option<BareJid> {
        let room = self.rooms.get(room)?;
        if nick == room.nick {
            return Some(self.own.clone());
        }
        room.occupants.get(nick).cloned().flatten()
    }

    /// The real address of who sent a message. In a room it comes from
    /// the occupants' presence; only an archived message, which the room
    /// stored, may name it itself, as occupants can put anything in theirs.
    pub(crate) fn real_sender(&self, message: &XmppMessage, archived: bool) -> Option<BareJid> {
        let Some(from) = &message.from else {
            return Some(self.own.clone());
        };
        let bare = from.to_bare();
        if message.type_ != MessageType::Groupchat || !self.rooms.contains_key(&bare) {
            return Some(bare);
        }
        if archived && let Some(jid) = message_real_jid(message) {
            return Some(jid);
        }
        self.occupant_jid(&bare, from.resource()?.as_str())
    }

    /// The rooms an address is a member of.
    pub(crate) fn rooms_with_member(&self, jid: &BareJid) -> Vec<BareJid> {
        self.rooms
            .iter()
            .filter(|(_, room)| room.members.contains(jid))
            .map(|(room, _)| room.clone())
            .collect()
    }

    pub(crate) async fn send_muc_iq(&mut self, iq: Iq, kind: MucIq) -> Result<()> {
        let id = match &iq {
            Iq::Get { id, .. } | Iq::Set { id, .. } => id.clone(),
            _ => unreachable!(),
        };
        self.muc.iqs.insert(id, kind);
        self.send(iq.into()).await
    }

    /// Stream setup: join the rooms known here at once (but those a
    /// resumed stream is still in), then whatever the bookmarks add.
    pub(crate) async fn rooms_stream_started(&mut self) -> Result<()> {
        self.muc.legacy_changes.stream_started();
        let rooms: Vec<BareJid> = self
            .rooms
            .iter()
            .filter(|(_, room)| !room.joined)
            .map(|(jid, _)| jid.clone())
            .collect();
        for jid in rooms {
            self.join_presence(&jid).await?;
        }
        let id = self.next_id("bookmarks");
        let iq = Iq::Get {
            from: None,
            to: None,
            id,
            payload: Element::builder("pubsub", ns::PUBSUB)
                .append(
                    Element::builder("items", ns::PUBSUB)
                        .attr(xml_ncname!("node").into(), ns::BOOKMARKS2)
                        .build(),
                )
                .build(),
        };
        self.send_muc_iq(iq, MucIq::Bookmarks).await
    }

    pub(crate) async fn join_presence(&mut self, jid: &BareJid) -> Result<()> {
        let Some(room) = self.rooms.get(jid) else {
            return Ok(());
        };
        let occupant = jid.with_resource_str(&room.nick)?;
        let mut muc = Muc::new().with_history(History::new().with_maxstanzas(0));
        if let Some(password) = &room.password {
            muc = muc.with_password(password.clone());
        }
        let mut presence = Presence::available().with_to(occupant).with_payload(muc);
        self.dress(&mut presence);
        self.send(presence.into()).await
    }

    /// Changes the user's nickname in a room (XEP-0045 §7.6): presence to
    /// the new occupant address, which the room answers with the old
    /// one leaving under the new name (status 303), or with an error.
    pub(crate) async fn set_nickname(&mut self, jid: BareJid, nick: String) -> Result<()> {
        let nick = nick.trim().to_owned();
        let Some(room) = self.rooms.get_mut(&jid).filter(|r| r.joined) else {
            anyhow::bail!("you are not in that room");
        };
        if nick.is_empty() || nick == room.nick {
            return Ok(());
        }
        let occupant = jid
            .with_resource_str(&nick)
            .map_err(|_| anyhow!("“{nick}” cannot be a nickname"))?;
        room.renaming = Some(nick);
        let mut presence = Presence::available().with_to(occupant);
        self.dress(&mut presence);
        self.send(presence.into()).await
    }

    /// Joins a room; `asked` opens it once joined.
    pub(crate) async fn join_room(
        &mut self,
        jid: BareJid,
        password: Option<String>,
        asked: bool,
    ) -> Result<()> {
        self.muc.invitations.remove(&jid);
        self.muc.removed.remove(&jid);
        if let Some(room) = self.rooms.get_mut(&jid) {
            room.asked |= asked;
            if room.joined && asked {
                self.ctx
                    .events
                    .send(RoomEvent::ConversationReady(ConversationId(
                        jid.to_string(),
                    )));
            }
            return Ok(());
        }
        let nick = self.own.node().map(|n| n.to_string()).unwrap_or_default();
        let mut room = Room::new(nick);
        room.asked = asked;
        room.password = password;
        self.rooms.insert(jid.clone(), room);
        self.join_presence(&jid).await
    }

    /// Leaves a room here and in the bookmarks.
    pub(crate) async fn leave_room(&mut self, jid: BareJid) -> Result<()> {
        let bookmarked = self.rooms.get(&jid).is_some_and(|r| r.bookmarked);
        self.forget_room(&jid).await?;
        if bookmarked {
            let id = self.next_id("bookmark");
            let iq = Iq::Set {
                from: None,
                to: None,
                id,
                payload: retract_request(&jid),
            };
            self.send_muc_iq(
                iq,
                MucIq::Bookmark {
                    room: jid,
                    item: None,
                    with_options: false,
                },
            )
            .await?;
        }
        Ok(())
    }

    /// Leaves a room on this device only.
    async fn forget_room(&mut self, jid: &BareJid) -> Result<()> {
        let Some(room) = self.rooms.remove(jid) else {
            return Ok(());
        };
        self.save_rooms();
        self.change_legacy_bookmark(jid.clone()).await?;
        self.open.remove(jid);
        self.history.remove(jid);
        self.ctx
            .events
            .send(RoomEvent::ConversationRemoved(ConversationId(
                jid.to_string(),
            )));
        if room.joined {
            let occupant = jid.with_resource_str(&room.nick)?;
            self.send(Presence::unavailable().with_to(occupant).into())
                .await?;
        }
        Ok(())
    }

    /// Answers an invitation: joins the room, or declines.
    pub(crate) async fn answer_invitation(&mut self, jid: BareJid, accept: bool) -> Result<()> {
        let Some(invitation) = self.muc.invitations.remove(&jid) else {
            anyhow::bail!("that invitation is no longer open");
        };
        if accept {
            return self.join_room(jid, invitation.password, true).await;
        }
        self.ctx
            .events
            .send(RoomEvent::ConversationRemoved(ConversationId(
                jid.to_string(),
            )));
        if invitation.mediated {
            let mut decline = XmppMessage::new(Some(Jid::from(jid)));
            decline.payloads.push(
                Element::builder("x", ns::MUC_USER)
                    .append(
                        Element::builder("decline", ns::MUC_USER)
                            .attr(xml_ncname!("to").into(), invitation.inviter.as_str())
                            .build(),
                    )
                    .build(),
            );
            self.send(decline.into()).await?;
        }
        Ok(())
    }

    /// Takes in an invitation to a room; `true` if the message was one.
    pub(crate) async fn on_invitation(&mut self, message: &XmppMessage) -> Result<bool> {
        if message.type_ == MessageType::Groupchat {
            return Ok(false);
        }
        let Some((room, invitation)) = parse_invitation(message) else {
            return Ok(false);
        };
        if !self.rooms.contains_key(&room) {
            log::info!("{}: invited to {room} by {}", self.own, invitation.inviter);
            let inviter = invitation.inviter.clone();
            let new = self
                .muc
                .invitations
                .insert(room.clone(), invitation)
                .is_none();
            self.update_room(&room);
            if new {
                self.notify_invitation(&room, &inviter).await?;
            }
        }
        Ok(true)
    }

    /// A room message that is no chat message: a new subject, or word that
    /// the room's configuration changed. `true` if that is all it was.
    pub(crate) async fn on_room_notice(&mut self, message: &XmppMessage) -> Result<bool> {
        if message.type_ != MessageType::Groupchat || !message.bodies.is_empty() {
            return Ok(false);
        }
        let Some(from) = &message.from else {
            return Ok(false);
        };
        let jid = from.to_bare();
        let Some(room) = self.rooms.get_mut(&jid) else {
            return Ok(false);
        };
        if let Some(subject) = message
            .subjects
            .get(&Lang(String::new()))
            .or_else(|| message.subjects.values().next())
        {
            let subject = Some(subject.trim().to_owned()).filter(|s| !s.is_empty());
            if room.subject != subject {
                room.subject = subject;
                self.send_details(&jid);
            }
            return Ok(true);
        }
        let config_changed = from.resource().is_none()
            && muc_user(&message.payloads).is_some_and(|user| {
                user.status.iter().any(|status| {
                    matches!(
                        status,
                        MucStatus::ConfigNonPrivacyRelated
                            | MucStatus::ConfigRoomNonAnonymous
                            | MucStatus::ConfigRoomSemiAnonymous
                            | MucStatus::ConfigRoomLoggingEnabled
                            | MucStatus::ConfigRoomLoggingDisabled
                    )
                })
            });
        if config_changed {
            self.request_room_info(&jid).await?;
        }
        Ok(config_changed)
    }

    /// A presence from a room or one of its occupants.
    pub(crate) async fn on_room_presence(
        &mut self,
        from: Jid,
        bare: BareJid,
        presence: Presence,
    ) -> Result<()> {
        let own = self.own.clone();
        let Some(room) = self.rooms.get_mut(&bare) else {
            return Ok(());
        };
        let nick = from.resource().map(|r| r.to_string());
        let is_self = presence
            .payloads
            .iter()
            .filter(|p| p.is("x", ns::MUC_USER))
            .filter_map(|p| MucUser::try_from(p.clone()).ok())
            .any(|u| u.status.contains(&MucStatus::SelfPresence))
            || nick.as_deref() == Some(room.nick.as_str());
        let (real, member) = occupant_item(&presence.payloads);
        let real = real.filter(|j| *j != own);
        match presence.type_ {
            PresenceType::Error if room.joined => {
                // A refused nickname change; the user stays as they were.
                if room.renaming.is_some() && room.renaming == nick {
                    room.renaming = None;
                    let name = room.name.clone().unwrap_or_else(|| bare.to_string());
                    let why = presence
                        .payloads
                        .iter()
                        .find(|p| p.name() == "error")
                        .and_then(|e| StanzaError::try_from(e.clone()).ok())
                        .map(|e| nickname_refusal(&e))
                        .unwrap_or_default();
                    self.ctx
                        .events
                        .error(format!("Could not change your nickname in {name}{why}"));
                    self.send_details(&bare);
                }
            }
            PresenceType::Error => {
                if !room.joined {
                    self.rooms.remove(&bare);
                    self.save_rooms();
                    self.ctx
                        .events
                        .send(RoomEvent::ConversationRemoved(ConversationId(
                            bare.to_string(),
                        )));
                    let why = presence
                        .payloads
                        .iter()
                        .find(|p| p.name() == "error")
                        .and_then(|e| StanzaError::try_from(e.clone()).ok())
                        .map(|e| join_refusal(&e))
                        .unwrap_or_default();
                    self.ctx.events.error(format!("Could not join {bare}{why}"));
                }
            }
            PresenceType::None if is_self => {
                if let Some(id) = occupant_id(&presence.payloads) {
                    room.own_occupant_id = Some(id.to_owned());
                }
                let user = muc_user(&presence.payloads);
                let created = user
                    .as_ref()
                    .is_some_and(|u| u.status.contains(&MucStatus::RoomHasBeenCreated));
                let rights_changed = match user.as_ref().and_then(|u| u.items.first()) {
                    Some(item) => {
                        let moderator = item.role == Role::Moderator;
                        let visitor = item.role == Role::Visitor;
                        let changed = room.affiliation != item.affiliation
                            || room.moderator != moderator
                            || room.visitor != visitor;
                        room.affiliation = item.affiliation.clone();
                        room.moderator = moderator;
                        room.visitor = visitor;
                        room.asked_to_write &= visitor;
                        changed
                    }
                    None => false,
                };
                if !room.joined {
                    room.joined = true;
                    room.info_ready = false;
                    let asked = std::mem::take(&mut room.asked);
                    let creating = room.creating.as_ref().map(|c| c.private);
                    self.save_rooms();
                    self.update_room(&bare);
                    if asked {
                        self.ctx
                            .events
                            .send(RoomEvent::ConversationReady(ConversationId(
                                bare.to_string(),
                            )));
                    }
                    self.room_joined(&bare).await?;
                    self.ask_archive(&bare).await?;
                    match creating {
                        Some(private) if created => {
                            let name = self.rooms.get(&bare).and_then(|r| r.name.clone());
                            let changes = RoomChanges {
                                name,
                                created: Some(private),
                                ..Default::default()
                            };
                            self.configure_room(&bare, changes).await?;
                        }
                        // Someone else made a room at this address first.
                        Some(_) => self.room_created(&bare).await?,
                        None => {}
                    }
                }
                if rights_changed {
                    self.send_details(&bare);
                    self.members_changed(&bare);
                    self.fetch_banned(&bare).await?;
                }
            }
            PresenceType::None => {
                if let Some(nick) = nick {
                    let power = crate::moderation::item_power(&presence.payloads);
                    room.powers.insert(nick.clone(), power);
                    let writes = muc_user(&presence.payloads)
                        .and_then(|user| user.items.into_iter().next())
                        .is_some_and(|item| item.role != Role::Visitor);
                    if writes {
                        room.asking_to_write.remove(&nick);
                        room.visitors.remove(&nick);
                    } else {
                        room.visitors.insert(nick.clone());
                    }
                    if let Some(id) = occupant_id(&presence.payloads) {
                        room.ids.insert(nick.clone(), id.to_owned());
                    }
                    room.occupants.insert(nick, real.clone());
                }
                if let (Some(jid), Some(true)) = (real, member)
                    && room.members.insert(jid.clone())
                {
                    self.member_joined(&bare, &jid).await?;
                }
                self.members_changed(&bare);
            }
            // A new nickname: the old one leaves, the new one comes next.
            PresenceType::Unavailable
                if is_self
                    && let Some(new) = muc_user(&presence.payloads)
                        .filter(|u| u.status.contains(&MucStatus::NewNick))
                        .and_then(|u| u.items.first().and_then(|i| i.nick.clone())) =>
            {
                if let Some(old) = &nick {
                    room.occupants.remove(old);
                    room.powers.remove(old);
                    room.visitors.remove(old);
                    room.ids.remove(old);
                }
                room.nick = new;
                room.renaming = None;
                let bookmarked = room.bookmarked;
                self.save_rooms();
                // Other devices join under the same name.
                if bookmarked {
                    self.publish_bookmark(&bare, true).await?;
                }
                self.send_details(&bare);
                self.members_changed(&bare);
            }
            PresenceType::Unavailable if is_self => {
                room.joined = false;
                if let Some(closed) = closed(&presence.payloads) {
                    let name = room.name.clone().unwrap_or_else(|| bare.to_string());
                    if !room.closing {
                        self.ctx
                            .events
                            .error(format!("{name} was closed by its owner{closed}"));
                    }
                    return self.leave_room(bare).await;
                }
                // Sent away (XEP-0045 §8.2, §9.1, §9.4, §10.2): the room
                // goes here and, through the bookmark, on other devices.
                let removal = muc_user(&presence.payloads).and_then(|user| {
                    let how = if user.status.contains(&MucStatus::Banned) {
                        "banned from"
                    } else if user.status.iter().any(|s| {
                        matches!(
                            s,
                            MucStatus::Kicked
                                | MucStatus::RemovalFromRoom
                                | MucStatus::ConfigMembersOnly
                        )
                    }) {
                        "removed from"
                    } else {
                        return None;
                    };
                    let reason = user
                        .items
                        .first()
                        .and_then(|item| item.reason.as_ref())
                        .map(|reason| format!(": {}", reason.0))
                        .unwrap_or_default();
                    Some((how, reason))
                });
                if let Some((how, reason)) = removal {
                    let name = room.name.clone().unwrap_or_else(|| bare.to_string());
                    self.muc.removed.insert(bare.clone());
                    self.ctx
                        .events
                        .error(format!("You were {how} {name}{reason}"));
                    self.leave_room(bare).await?;
                }
            }
            PresenceType::Unavailable => {
                if let Some(nick) = &nick {
                    room.asking_to_write.remove(nick);
                    room.occupants.remove(nick);
                    room.powers.remove(nick);
                    room.visitors.remove(nick);
                    room.ids.remove(nick);
                }
                // Their membership ended: kicked, banned or let go.
                if let (Some(jid), Some(false)) = (real, member)
                    && room.members.remove(&jid)
                {
                    self.security_changed(&jid);
                }
                if let Some(nick) = nick {
                    self.set_typing(&bare, nick, false);
                }
                self.members_changed(&bare);
            }
            _ => {}
        }
        Ok(())
    }

    /// After joining: learn what the room is like, and keep it in the
    /// bookmarks.
    async fn room_joined(&mut self, jid: &BareJid) -> Result<()> {
        self.request_room_info(jid).await?;
        if self.muc.bookmarks == Some(true) && self.rooms.get(jid).is_some_and(|r| !r.bookmarked) {
            self.publish_bookmark(jid, true).await?;
        }
        if self.muc.bookmarks == Some(false) {
            self.change_legacy_bookmark(jid.clone()).await?;
        }
        Ok(())
    }

    /// Asks the room what it is like: its name, and whether it is private.
    pub(crate) async fn request_room_info(&mut self, jid: &BareJid) -> Result<()> {
        let id = self.next_id("room-info");
        let iq = Iq::from_get(id, DiscoInfoQuery { node: None }).with_to(Jid::from(jid.clone()));
        self.send_muc_iq(iq, MucIq::Info(jid.clone())).await
    }

    pub(crate) async fn publish_bookmark(
        &mut self,
        jid: &BareJid,
        with_options: bool,
    ) -> Result<()> {
        // Until the bookmarks are here, publishing one could undo what
        // another client did to it; `add_bookmark` publishes the changes
        // that waited.
        let ready = self.muc.bookmarks == Some(true);
        let level = self.notify_level(jid);
        let Some(room) = self.rooms.get_mut(jid) else {
            return Ok(());
        };
        room.republish = !ready;
        if !ready {
            return Ok(());
        }
        notify_sync::write(&mut room.extensions, level, crate::CLIENT_TYPE);
        let conference = conference_element(room);
        let id = self.next_id("bookmark");
        let iq = Iq::Set {
            from: None,
            to: None,
            id,
            payload: publish_request(jid, conference.clone(), with_options),
        };
        self.send_muc_iq(
            iq,
            MucIq::Bookmark {
                room: jid.clone(),
                item: Some(conference),
                with_options,
            },
        )
        .await
    }

    /// Someone became a member of a private room: encrypt for them too.
    pub(crate) async fn member_joined(&mut self, room: &BareJid, jid: &BareJid) -> Result<()> {
        if self.rooms.get(room).is_some_and(|r| r.private) {
            self.prepare_member_keys(jid).await?;
            self.update_room(room);
            self.notify_security(room);
        }
        Ok(())
    }

    pub(crate) async fn on_muc_iq(
        &mut self,
        kind: MucIq,
        result: Result<Option<Element>, StanzaError>,
    ) -> Result<()> {
        match kind {
            MucIq::Info(jid) => {
                let Ok(Some(payload)) = result else {
                    return Ok(());
                };
                let info = DiscoInfoResult::try_from(payload)?;
                if !self.rooms.contains_key(&jid) {
                    return Ok(());
                }
                // The room's picture (XEP-0486), from its vCard.
                let avatar = info
                    .extensions
                    .iter()
                    .flat_map(|form| &form.fields)
                    .find(|field| field.var.as_deref() == Some(crate::avatar::ROOM_AVATAR_FIELD))
                    .and_then(|field| field.values.first().cloned());
                self.set_room_avatar(&jid, avatar);
                let Some(room) = self.rooms.get_mut(&jid) else {
                    return Ok(());
                };
                let has = |feature: &str| info.features.iter().any(|f| f == feature);
                room.members_only = has("muc_membersonly");
                room.moderated = has("muc_moderated");
                room.occupant_ids = has(crate::parse::NS_OCCUPANT_ID);
                room.moderate = [crate::parse::NS_MODERATE, crate::parse::NS_MODERATE_0]
                    .into_iter()
                    .find(|ns| has(ns));
                room.private = has("muc_nonanonymous") && room.members_only;
                room.info_ready = true;
                let name = info
                    .identities
                    .iter()
                    .find(|i| i.category == "conference")
                    .and_then(|i| i.name.clone())
                    .filter(|n| {
                        !n.is_empty() && *n != jid.node().map(|n| n.as_str()).unwrap_or("")
                    });
                let renamed = name.is_some() && room.name != name;
                if renamed {
                    room.name = name;
                }
                let private = room.private;
                let bookmarked = room.bookmarked;
                let known: Vec<BareJid> = room.members.iter().cloned().collect();
                if renamed {
                    self.rename_private_chats(&jid);
                    self.save_rooms();
                    // Other clients name the room from the bookmark.
                    if bookmarked {
                        self.publish_bookmark(&jid, true).await?;
                    }
                }
                self.send_details(&jid);
                if private {
                    // Members seen in presence before the room said it was
                    // private.
                    for member in known {
                        self.prepare_member_keys(&member).await?;
                    }
                    for affiliation in ["owner", "admin", "member"] {
                        let id = self.next_id("room-members");
                        let iq = Iq::Get {
                            from: None,
                            to: Some(Jid::from(jid.clone())),
                            id,
                            payload: affiliation_request(affiliation),
                        };
                        self.send_muc_iq(iq, MucIq::Members(jid.clone())).await?;
                    }
                }
                self.update_room(&jid);
                if private && self.open.contains(&jid) {
                    self.conversation_opened(&jid).await?;
                } else {
                    self.notify_security(&jid);
                }
            }
            MucIq::Members(jid) => {
                let members = match result {
                    Ok(Some(query)) => parse_affiliations(&query),
                    Ok(None) => Vec::new(),
                    Err(e) => {
                        // Rooms may keep the list to their admins; the
                        // occupants' presence still names who is in.
                        log::info!("members of {jid}: {:?}", e.defined_condition);
                        return Ok(());
                    }
                };
                let own = self.own.clone();
                let mut added = Vec::new();
                if let Some(room) = self.rooms.get_mut(&jid) {
                    for member in members.into_iter().filter(|m| *m != own) {
                        if room.members.insert(member.clone()) {
                            added.push(member);
                        }
                    }
                }
                for member in added {
                    self.member_joined(&jid, &member).await?;
                }
            }
            MucIq::Bookmarks => {
                self.on_bookmarks(result).await?;
                self.fetch_legacy_bookmarks().await?;
                self.write_all_legacy_bookmarks().await?
            }
            // No such list, more often than not.
            MucIq::LegacyBookmarks => self.on_legacy_bookmarks(result.ok().flatten()).await?,
            MucIq::LegacyList(place) => self.on_legacy_list(place, result).await?,
            MucIq::LegacyWritten(place) => {
                if let Err(e) = &result {
                    log::info!("bookmarks for older clients: {:?}", e.defined_condition);
                }
                self.legacy_list_done(place, result.is_ok()).await?
            }
            MucIq::ConfigForm { room, changes } => {
                self.on_config_form(room, changes, result).await?
            }
            MucIq::Configured {
                room,
                from_form,
                password,
            } => {
                self.on_configured(room, from_form, password, result)
                    .await?
            }
            MucIq::Destroy(room) => self.on_destroyed(room, result),
            MucIq::Membership { room, jid } => self.on_membership(room, jid, result).await?,
            MucIq::Bookmark {
                room,
                item,
                with_options,
            } => match (result, item) {
                (Ok(_), Some(item)) => {
                    let level = self.notify_level(&room);
                    if let Some(r) = self.rooms.get_mut(&room) {
                        r.bookmarked = true;
                        // Unless the user changed it again meanwhile.
                        if published_level(&item) == level {
                            r.notify_changed = false;
                        }
                        self.save_rooms();
                    }
                    self.change_legacy_bookmark(room).await?;
                }
                (Ok(_), None) => {}
                // Servers without publish options refuse them; publish
                // without.
                (Err(e), Some(_)) if with_options => {
                    log::info!("bookmark with options failed: {:?}", e.defined_condition);
                    self.publish_bookmark(&room, false).await?;
                }
                (Err(e), _) => log::warn!("bookmark of {room}: {:?}", e.defined_condition),
            },
        }
        Ok(())
    }

    /// The bookmarks as the stream started: join what they add, publish
    /// rooms only known here, and leave rooms other clients removed.
    async fn on_bookmarks(&mut self, result: Result<Option<Element>, StanzaError>) -> Result<()> {
        let bookmarks = match result {
            Ok(Some(pubsub)) => pubsub
                .get_child("items", ns::PUBSUB)
                .map(|items| parse_bookmarks(items, ns::PUBSUB))
                .unwrap_or_default(),
            Ok(None) => Vec::new(),
            Err(e) if e.defined_condition == DefinedCondition::ItemNotFound => Vec::new(),
            Err(e) => {
                log::info!("no bookmarks on the server: {:?}", e.defined_condition);
                self.muc.bookmarks = Some(false);
                return Ok(());
            }
        };
        self.muc.bookmarks = Some(true);
        let saved: HashSet<BareJid> = bookmarks.iter().map(|b| b.room.clone()).collect();
        for bookmark in bookmarks {
            self.add_bookmark(bookmark).await?;
        }
        // Rooms joined before bookmarks were kept, or joined while the
        // answer was on its way, are published now.
        let local: Vec<(BareJid, bool, bool)> = self
            .rooms
            .iter()
            .filter(|(jid, _)| !saved.contains(*jid))
            .map(|(jid, room)| (jid.clone(), room.bookmarked, room.joined))
            .collect();
        for (jid, bookmarked, active) in local {
            if bookmarked {
                log::info!("{}: {jid} left on another device", self.own);
                self.forget_room(&jid).await?;
            } else if active {
                self.publish_bookmark(&jid, true).await?;
            }
        }
        Ok(())
    }

    /// A bookmark fetched or pushed: join its room if it says so.
    async fn add_bookmark(&mut self, bookmark: Bookmark) -> Result<()> {
        let level = notify_sync::read(&bookmark.extensions, crate::CLIENT_TYPE);
        if let Some(room) = self.rooms.get_mut(&bookmark.room) {
            let first = !room.bookmarked;
            room.bookmarked = true;
            room.extensions = bookmark.extensions;
            let changed_here = room.notify_changed;
            let republish = room.republish;
            if bookmark.name.is_some() && room.name.is_none() {
                room.name = bookmark.name;
            }
            if first {
                self.save_rooms();
            }
            if let Some(level) = level.filter(|_| !changed_here) {
                self.notify_synced(&bookmark.room, level);
            }
            // A level set here only, perhaps before bookmarks had a place
            // for it, or while offline.
            let differs = self.notify_level(&bookmark.room) != level.unwrap_or_default();
            if differs || republish {
                self.publish_bookmark(&bookmark.room, true).await?;
            }
            return Ok(());
        }
        if !bookmark.autojoin || self.muc.removed.contains(&bookmark.room) {
            return Ok(());
        }
        let nick = bookmark
            .nick
            .unwrap_or_else(|| self.own.node().map(|n| n.to_string()).unwrap_or_default());
        let mut room = Room::new(nick);
        room.name = bookmark.name;
        room.password = bookmark.password;
        room.bookmarked = true;
        room.extensions = bookmark.extensions;
        self.muc.invitations.remove(&bookmark.room);
        self.rooms.insert(bookmark.room.clone(), room);
        self.save_rooms();
        if let Some(level) = level {
            self.notify_synced(&bookmark.room, level);
        }
        self.update_room(&bookmark.room);
        self.join_presence(&bookmark.room).await
    }

    /// A change to the bookmarks from another client (or this one);
    /// `true` if the message was one.
    pub(crate) async fn on_bookmarks_event(&mut self, message: &XmppMessage) -> Result<bool> {
        let from_own = message
            .from
            .as_ref()
            .is_none_or(|f| f.to_bare() == self.own);
        let Some(items) = message
            .payloads
            .iter()
            .find(|p| p.is("event", ns::PUBSUB_EVENT))
            .and_then(|event| event.get_child("items", ns::PUBSUB_EVENT))
            .filter(|items| items.attr("node") == Some(ns::BOOKMARKS2))
        else {
            return Ok(false);
        };
        if !from_own {
            return Ok(true);
        }
        for bookmark in parse_bookmarks(items, ns::PUBSUB_EVENT) {
            self.add_bookmark(bookmark).await?;
        }
        for room in parse_retracted(items) {
            if self.rooms.get(&room).is_some_and(|r| r.bookmarked) {
                self.forget_room(&room).await?;
            }
        }
        Ok(true)
    }

    fn rooms_path(&self) -> Option<std::path::PathBuf> {
        self.ctx
            .storage
            .account_dir(&self.ctx.account)
            .ok()
            .map(|d| d.join("xmpp-rooms.json"))
    }

    pub(crate) fn load_rooms(&mut self) {
        let saved: Vec<SavedRoom> = self
            .rooms_path()
            .and_then(|p| caelum_core::fs::read(p).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        for saved in saved {
            if let Ok(jid) = BareJid::new(&saved.jid) {
                let mut room = Room::new(saved.nick);
                room.name = saved.name;
                room.password = saved.password;
                room.bookmarked = saved.bookmarked;
                room.notify_changed = saved.notify_changed;
                self.rooms.insert(jid, room);
            }
        }
    }

    pub(crate) fn save_rooms(&self) {
        let rooms: Vec<SavedRoom> = self
            .rooms
            .iter()
            .map(|(jid, room)| SavedRoom {
                jid: jid.to_string(),
                nick: room.nick.clone(),
                name: room.name.clone(),
                password: room.password.clone(),
                bookmarked: room.bookmarked,
                notify_changed: room.notify_changed,
            })
            .collect();
        if let Some(path) = self.rooms_path()
            && let Err(e) = serde_json::to_vec(&rooms)
                .map_err(anyhow::Error::from)
                .and_then(|b| caelum_core::fs::write(path, b).map_err(Into::into))
        {
            log::error!("saving rooms: {e:#}");
        }
    }

    pub(crate) fn require_room(&self, jid: &BareJid) -> Result<&Room> {
        self.rooms
            .get(jid)
            .ok_or_else(|| anyhow!("{jid} is not a group chat"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bookmarks_are_read() {
        let items: Element = "<items xmlns='http://jabber.org/protocol/pubsub' \
             node='urn:xmpp:bookmarks:1'>\
             <item id='club@conference.example.org'>\
             <conference xmlns='urn:xmpp:bookmarks:1' name='Book club' autojoin='true'>\
             <nick>juliet</nick></conference></item>\
             <item id='quiet@conference.example.org'>\
             <conference xmlns='urn:xmpp:bookmarks:1'/></item>\
             <item id='not a jid@@'><conference xmlns='urn:xmpp:bookmarks:1'/></item>\
             </items>"
            .parse()
            .unwrap();
        let bookmarks = parse_bookmarks(&items, ns::PUBSUB);
        assert_eq!(
            bookmarks,
            vec![
                Bookmark {
                    room: BareJid::new("club@conference.example.org").unwrap(),
                    name: Some("Book club".into()),
                    nick: Some("juliet".into()),
                    password: None,
                    autojoin: true,
                    extensions: Vec::new(),
                },
                Bookmark {
                    room: BareJid::new("quiet@conference.example.org").unwrap(),
                    name: None,
                    nick: None,
                    password: None,
                    autojoin: false,
                    extensions: Vec::new(),
                },
            ]
        );
    }

    #[test]
    fn retractions_are_read() {
        let items: Element = "<items xmlns='http://jabber.org/protocol/pubsub#event' \
             node='urn:xmpp:bookmarks:1'><retract id='club@conference.example.org'/></items>"
            .parse()
            .unwrap();
        assert_eq!(
            parse_retracted(&items),
            vec![BareJid::new("club@conference.example.org").unwrap()]
        );
    }

    #[test]
    fn a_published_bookmark_joins_and_stays_private() {
        let mut room = Room::new("romeo".into());
        room.name = Some("Book club".into());
        room.extensions = vec!["<color xmlns='urn:example'/>".parse().unwrap()];
        notify_sync::write(&mut room.extensions, NotifyLevel::Off, "pc");
        let jid = BareJid::new("club@conference.example.org").unwrap();
        let xml = String::from(&publish_request(&jid, conference_element(&room), true));
        assert!(xml.contains("id='club@conference.example.org'"), "{xml}");
        assert!(xml.contains("autojoin='true'"), "{xml}");
        assert!(xml.contains("<nick>romeo</nick>"), "{xml}");
        assert!(xml.contains("whitelist"), "{xml}");
        let item: Element = format!(
            "<item xmlns='http://jabber.org/protocol/pubsub' id='{jid}'>{}</item>",
            String::from(&conference_element(&room))
        )
        .parse()
        .unwrap();
        let bookmark = Bookmark::parse(&item).unwrap();
        assert_eq!(bookmark.nick.as_deref(), Some("romeo"));
        assert!(bookmark.autojoin);
        assert_eq!(bookmark.extensions, room.extensions);
        assert_eq!(
            published_level(&conference_element(&room)),
            NotifyLevel::Off
        );
    }

    #[test]
    fn member_lists_are_read() {
        let query: Element = "<query xmlns='http://jabber.org/protocol/muc#admin'>\
             <item affiliation='member' jid='juliet@example.org' nick='juliet'/>\
             <item affiliation='member' jid='nurse@example.org/phone'/>\
             <item affiliation='member'/></query>"
            .parse()
            .unwrap();
        assert_eq!(
            parse_affiliations(&query),
            vec![
                BareJid::new("juliet@example.org").unwrap(),
                BareJid::new("nurse@example.org").unwrap(),
            ]
        );
    }

    #[test]
    fn invitations_are_read() {
        let direct: XmppMessage = "<message xmlns='jabber:client' from='juliet@example.org/phone' \
             to='romeo@example.org'><x xmlns='jabber:x:conference' \
             jid='club@conference.example.org' password='secret'/></message>"
            .parse::<Element>()
            .unwrap()
            .try_into()
            .unwrap();
        let (room, invitation) = parse_invitation(&direct).unwrap();
        assert_eq!(room.as_str(), "club@conference.example.org");
        assert_eq!(invitation.inviter.as_str(), "juliet@example.org");
        assert_eq!(invitation.password.as_deref(), Some("secret"));
        assert!(!invitation.mediated);

        let mediated: XmppMessage = "<message xmlns='jabber:client' \
             from='club@conference.example.org' to='romeo@example.org'>\
             <x xmlns='http://jabber.org/protocol/muc#user'>\
             <invite from='juliet@example.org/phone'><reason>Join us</reason></invite>\
             </x></message>"
            .parse::<Element>()
            .unwrap()
            .try_into()
            .unwrap();
        let (room, invitation) = parse_invitation(&mediated).unwrap();
        assert_eq!(room.as_str(), "club@conference.example.org");
        assert_eq!(invitation.inviter.as_str(), "juliet@example.org");
        assert!(invitation.mediated);

        let plain: XmppMessage = "<message xmlns='jabber:client' from='juliet@example.org/phone' \
             to='romeo@example.org'><body>hi</body></message>"
            .parse::<Element>()
            .unwrap()
            .try_into()
            .unwrap();
        assert!(parse_invitation(&plain).is_none());
    }

    #[test]
    fn occupants_show_their_address_and_membership() {
        let presence: Element = "<presence xmlns='jabber:client' \
             from='club@conference.example.org/juliet'>\
             <x xmlns='http://jabber.org/protocol/muc#user'>\
             <item affiliation='member' role='participant' jid='juliet@example.org/phone'/>\
             </x></presence>"
            .parse()
            .unwrap();
        let presence = Presence::try_from(presence).unwrap();
        let (jid, member) = occupant_item(&presence.payloads);
        assert_eq!(jid.unwrap().as_str(), "juliet@example.org");
        assert_eq!(member, Some(true));
    }
}
