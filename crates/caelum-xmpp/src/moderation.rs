// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Moderating a group chat (XEP-0045 §8–§10): removing (kicking) and
//! banning occupants, letting banned people back, and changing who is an
//! admin, a moderator or a plain member; and deleting others' messages
//! (XEP-0425).
//!
//! The UI moderates Matrix rooms by power level, so a room's ranks map to
//! levels: owners are owners, admins 100, moderators (by role) 50, and
//! everyone else 0. Removing someone takes a moderator, banning and giving
//! ranks an admin, as XEP-0045 has it.

use std::collections::HashMap;

use anyhow::{Context as _, Result, anyhow, bail};
use caelum_core::{ConversationId, Member, Membership, OWNER_POWER, RoomSettings};
use tokio_xmpp::jid::{BareJid, Jid};
use tokio_xmpp::minidom::Element;
use tokio_xmpp::minidom::rxml::xml_ncname;
use tokio_xmpp::parsers::muc::user::{Affiliation, Role};
use tokio_xmpp::parsers::ns;
use tokio_xmpp::parsers::stanza_error::{DefinedCondition, StanzaError};

use crate::Session;
use crate::parse::{NS_FASTEN, NS_MODERATE, NS_MODERATE_0, NS_RETRACT, NS_RETRACT_0};

const NS_MUC_ADMIN: &str = "http://jabber.org/protocol/muc#admin";

/// The power level of an admin.
const ADMIN: i64 = 100;
/// The power level of a moderator.
pub const MODERATOR: i64 = 50;

#[derive(Default)]
pub struct ModerationSession {
    pub iqs: HashMap<String, ModerationIq>,
}

pub enum ModerationIq {
    /// The people banned from a room, for its admins.
    Banned(BareJid),
    /// A change to an occupant's role or affiliation.
    Change { room: BareJid, what: &'static str },
    /// Deleting someone's message.
    Delete,
}

/// The power level of a rank in a room.
pub fn power(affiliation: &Affiliation, role: &Role) -> i64 {
    match affiliation {
        Affiliation::Owner => OWNER_POWER,
        Affiliation::Admin => ADMIN,
        _ if *role == Role::Moderator => MODERATOR,
        _ => 0,
    }
}

/// The power level a room's `<item/>` gives an occupant.
pub fn item_power(payloads: &[Element]) -> i64 {
    let Some(item) = payloads
        .iter()
        .filter(|p| p.is("x", ns::MUC_USER))
        .find_map(|x| x.get_child("item", ns::MUC_USER))
    else {
        return 0;
    };
    let affiliation = match item.attr("affiliation") {
        Some("owner") => Affiliation::Owner,
        Some("admin") => Affiliation::Admin,
        _ => Affiliation::None,
    };
    let role = match item.attr("role") {
        Some("moderator") => Role::Moderator,
        _ => Role::Participant,
    };
    power(&affiliation, &role)
}

/// A muc#admin query with one item: `attr` set to `value` for whom
/// `target` names (`nick` or `jid`), with an optional reason.
fn admin_query(target: (&str, &str), attr: &str, value: &str, reason: Option<&str>) -> Element {
    let (key, who) = target;
    let mut item = Element::builder("item", NS_MUC_ADMIN);
    item = match key {
        "nick" => item.attr(xml_ncname!("nick").into(), who),
        _ => item.attr(xml_ncname!("jid").into(), who),
    };
    item = match attr {
        "role" => item.attr(xml_ncname!("role").into(), value),
        _ => item.attr(xml_ncname!("affiliation").into(), value),
    };
    if let Some(reason) = reason.map(str::trim).filter(|r| !r.is_empty()) {
        item = item.append(
            Element::builder("reason", NS_MUC_ADMIN)
                .append(reason)
                .build(),
        );
    }
    Element::builder("query", NS_MUC_ADMIN)
        .append(item.build())
        .build()
}

/// The addresses in a muc#admin list answer.
fn listed(query: &Element) -> Vec<BareJid> {
    query
        .children()
        .filter(|c| c.is("item", NS_MUC_ADMIN))
        .filter_map(|item| Jid::new(item.attr("jid")?).ok())
        .map(|jid| jid.to_bare())
        .collect()
}

/// Why a room refused a change, for the user.
fn refusal(error: &StanzaError, what: &str) -> String {
    let said = error
        .texts
        .values()
        .next()
        .map(|t| format!(": {t}"))
        .unwrap_or_default();
    match error.defined_condition {
        DefinedCondition::NotAllowed | DefinedCondition::Forbidden => {
            format!("The room does not let you {what}{said}")
        }
        DefinedCondition::ItemNotFound => format!("They are no longer in the room{said}"),
        _ => format!("Could not {what}{said}"),
    }
}

impl Session {
    /// What the user may do to a room's occupants, for its details.
    pub(crate) fn moderation_settings(&self, jid: &BareJid) -> Option<RoomSettings> {
        let room = self.rooms.get(jid).filter(|r| r.joined)?;
        let role = if room.moderator {
            Role::Moderator
        } else {
            Role::Participant
        };
        Some(RoomSettings {
            own_power: power(&room.affiliation, &role),
            kick_power: MODERATOR,
            ban_power: ADMIN,
            change_power: ADMIN,
            can_give_voice: room.moderated && room.moderator,
            redact_power: room.moderate.map(|_| MODERATOR),
            ..Default::default()
        })
    }

    /// The room and nickname an occupant's id (`room/nick`) names.
    pub(crate) fn occupant(
        &self,
        conversation: &ConversationId,
        user: &str,
    ) -> Result<(BareJid, String)> {
        let room = BareJid::new(&conversation.0)?;
        if user == self.own.as_str()
            && let Some(own) = self.rooms.get(&room)
        {
            return Ok((room, own.nick.clone()));
        }
        let nick = Jid::new(user)
            .ok()
            .filter(|j| j.to_bare() == room)
            .and_then(|j| j.resource().map(|r| r.to_string()))
            .ok_or_else(|| anyhow!("{user} is not in this room"))?;
        Ok((room, nick))
    }

    /// The real address of an occupant, which affiliations are kept by.
    fn occupant_address(&self, room: &BareJid, nick: &str) -> Result<BareJid> {
        self.occupant_jid(room, nick).with_context(|| {
            format!("The room does not show {nick}'s address, which this change needs")
        })
    }

    async fn send_admin(
        &mut self,
        room: BareJid,
        query: Element,
        what: &'static str,
    ) -> Result<()> {
        let id = self.next_id("moderate");
        self.moderation.iqs.insert(
            id.clone(),
            ModerationIq::Change {
                room: room.clone(),
                what,
            },
        );
        self.send(crate::iq_set(id, Some(Jid::from(room)), query).into())
            .await
    }

    /// Removes an occupant, who may come back (XEP-0045 §8.2).
    pub(crate) async fn kick(
        &mut self,
        conversation: ConversationId,
        user: String,
        reason: Option<String>,
    ) -> Result<()> {
        let (room, nick) = self.occupant(&conversation, &user)?;
        let query = admin_query(("nick", &nick), "role", "none", reason.as_deref());
        self.send_admin(room, query, "remove them").await
    }

    /// Bans an occupant by their address (XEP-0045 §9.1).
    pub(crate) async fn ban(
        &mut self,
        conversation: ConversationId,
        user: String,
        reason: Option<String>,
    ) -> Result<()> {
        let (room, nick) = self.occupant(&conversation, &user)?;
        let address = self.occupant_address(&room, &nick)?;
        let query = admin_query(
            ("jid", address.as_str()),
            "affiliation",
            "outcast",
            reason.as_deref(),
        );
        self.send_admin(room, query, "ban them").await
    }

    /// Lets a banned address back in.
    pub(crate) async fn unban(&mut self, conversation: ConversationId, user: String) -> Result<()> {
        let room = BareJid::new(&conversation.0)?;
        let address = BareJid::new(&user)?;
        let query = admin_query(("jid", address.as_str()), "affiliation", "none", None);
        self.send_admin(room, query, "let them back").await
    }

    /// Makes an occupant an admin, a moderator or a plain member: admins by
    /// affiliation (§10.6), moderators by role (§8.4, for as long as they
    /// stay), members by taking away either.
    pub(crate) async fn set_rank(
        &mut self,
        conversation: ConversationId,
        user: String,
        level: i64,
    ) -> Result<()> {
        let (room, nick) = self.occupant(&conversation, &user)?;
        let current = self
            .rooms
            .get(&room)
            .and_then(|r| r.powers.get(&nick))
            .copied()
            .unwrap_or(0);
        let query = match level {
            ADMIN => {
                let address = self.occupant_address(&room, &nick)?;
                admin_query(("jid", address.as_str()), "affiliation", "admin", None)
            }
            MODERATOR if current >= ADMIN => {
                bail!("Make them a member first: admins are moderators already")
            }
            MODERATOR => admin_query(("nick", &nick), "role", "moderator", None),
            _ if current >= ADMIN => {
                let address = self.occupant_address(&room, &nick)?;
                admin_query(("jid", address.as_str()), "affiliation", "member", None)
            }
            _ => admin_query(("nick", &nick), "role", "participant", None),
        };
        self.send_admin(room, query, "change their role").await
    }

    /// Lets an occupant write in a moderated room, or only read (XEP-0045
    /// §8.3, §8.5), for as long as they stay.
    pub(crate) async fn set_voice(
        &mut self,
        conversation: ConversationId,
        user: String,
        voice: bool,
    ) -> Result<()> {
        let (room, nick) = self.occupant(&conversation, &user)?;
        // A request they made meanwhile is answered with this.
        if let Some(r) = self.rooms.get_mut(&room) {
            r.asking_to_write.remove(&nick);
        }
        let role = if voice { "participant" } else { "visitor" };
        let query = admin_query(("nick", &nick), "role", role, None);
        self.send_admin(room, query, "change who may write").await
    }

    /// Asks a room for the people banned from it, which only its admins may
    /// see; `list_members` adds them.
    pub(crate) async fn fetch_banned(&mut self, room: &BareJid) -> Result<()> {
        if !self.rooms.get(room).is_some_and(|r| r.is_admin()) {
            return Ok(());
        }
        let id = self.next_id("banned");
        self.moderation
            .iqs
            .insert(id.clone(), ModerationIq::Banned(room.clone()));
        let query = Element::builder("query", NS_MUC_ADMIN)
            .append(
                Element::builder("item", NS_MUC_ADMIN)
                    .attr(xml_ncname!("affiliation").into(), "outcast")
                    .build(),
            )
            .build();
        self.send(crate::iq_get(id, Some(Jid::from(room.clone())), query).into())
            .await
    }

    pub(crate) async fn on_moderation_iq(
        &mut self,
        kind: ModerationIq,
        result: Result<Option<Element>, StanzaError>,
    ) -> Result<()> {
        match (kind, result) {
            (ModerationIq::Banned(room), Ok(query)) => {
                let banned = query.as_ref().map(listed).unwrap_or_default();
                if let Some(r) = self.rooms.get_mut(&room) {
                    r.banned = banned;
                }
                self.list_members(ConversationId(room.to_string()));
            }
            (ModerationIq::Banned(room), Err(e)) => {
                log::info!("banned from {room}: {:?}", e.defined_condition);
            }
            // The room's presence tells everyone, and the list follows;
            // the banned list changes only here.
            (ModerationIq::Change { room, .. }, Ok(_)) => self.fetch_banned(&room).await?,
            (ModerationIq::Change { what, .. }, Err(error)) => {
                self.ctx.events.error(refusal(&error, what));
            }
            // The room tells everyone, the user too.
            (ModerationIq::Delete, Ok(_)) => {}
            (ModerationIq::Delete, Err(error)) => {
                let message = match error.defined_condition {
                    DefinedCondition::ItemNotFound => {
                        "The room no longer has that message".to_owned()
                    }
                    _ => refusal(&error, "delete that message"),
                };
                self.ctx.events.error(message);
            }
        }
        Ok(())
    }

    /// Asks a room to delete someone's message for everyone, as its
    /// moderator (XEP-0425).
    pub(crate) async fn moderate_message(&mut self, room: BareJid, id: &str) -> Result<()> {
        let target = self.reference(&room, id)?;
        let joined = self.rooms.get(&room).filter(|r| r.joined);
        let Some(ns) = joined.and_then(|r| r.moderate) else {
            bail!("this room does not let moderators delete messages");
        };
        if !joined.is_some_and(|r| r.moderator) {
            bail!("only the room's moderators can delete other people's messages");
        }
        // With the messages that show as part of it.
        let mut targets = vec![target];
        targets.extend(self.timelines.link_references(&room, id, true));
        for target in targets {
            self.moderate(&room, &target, ns).await?;
        }
        Ok(())
    }

    async fn moderate(&mut self, room: &BareJid, target: &str, ns: &str) -> Result<()> {
        let retract = |ns| Element::builder("retract", ns).build();
        let payload = if ns == NS_MODERATE {
            Element::builder("moderate", NS_MODERATE)
                .attr(xml_ncname!("id").into(), target)
                .append(retract(NS_RETRACT))
                .build()
        } else {
            Element::builder("apply-to", NS_FASTEN)
                .attr(xml_ncname!("id").into(), target)
                .append(
                    Element::builder("moderate", NS_MODERATE_0)
                        .append(retract(NS_RETRACT_0))
                        .build(),
                )
                .build()
        };
        let id = self.next_id("moderate");
        self.moderation.iqs.insert(id.clone(), ModerationIq::Delete);
        self.send(crate::iq_set(id, Some(Jid::from(room.clone())), payload).into())
            .await
    }

    /// The people banned from a room, as members to list after the rest.
    pub(crate) fn banned_members(&self, room: &BareJid) -> Vec<Member> {
        self.rooms
            .get(room)
            .map(|r| {
                r.banned
                    .iter()
                    .map(|jid| Member {
                        membership: Membership::Banned,
                        ..Member::new(jid.to_string(), jid.to_string())
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Lists the members again where the room is open, after someone came,
    /// went or changed rank.
    pub(crate) fn members_changed(&self, room: &BareJid) {
        if self.open.contains(room) {
            self.list_members(ConversationId(room.to_string()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranks_map_to_power_levels() {
        assert_eq!(power(&Affiliation::Owner, &Role::Moderator), OWNER_POWER);
        assert_eq!(power(&Affiliation::Admin, &Role::Moderator), ADMIN);
        assert_eq!(power(&Affiliation::Member, &Role::Moderator), MODERATOR);
        assert_eq!(power(&Affiliation::Member, &Role::Participant), 0);
        let presence: Element = "<x xmlns='http://jabber.org/protocol/muc#user'>\
            <item affiliation='admin' role='moderator'/></x>"
            .parse()
            .unwrap();
        assert_eq!(item_power(&[presence]), ADMIN);
    }

    #[test]
    fn a_ban_names_the_address_and_the_reason() {
        let query = admin_query(
            ("jid", "troll@example.org"),
            "affiliation",
            "outcast",
            Some("Spam"),
        );
        let item = query.get_child("item", NS_MUC_ADMIN).unwrap();
        assert_eq!(item.attr("jid"), Some("troll@example.org"));
        assert_eq!(item.attr("affiliation"), Some("outcast"));
        assert_eq!(
            item.get_child("reason", NS_MUC_ADMIN).unwrap().text(),
            "Spam"
        );
        let kick = admin_query(("nick", "troll"), "role", "none", Some("  "));
        let item = kick.get_child("item", NS_MUC_ADMIN).unwrap();
        assert_eq!(item.attr("nick"), Some("troll"));
        assert!(item.get_child("reason", NS_MUC_ADMIN).is_none());
    }
}
