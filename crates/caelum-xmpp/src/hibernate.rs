// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Leaving the session to the server while the app does not run, and
//! taking it up again in the next run.
//!
//! With push set up, stopping does not close the stream: it is left for
//! the server to resume (XEP-0198), with the client marked inactive
//! (XEP-0352). The rooms stay joined, and the server wakes the app through
//! the push app server for what arrives, group chat messages included. The
//! next run resumes the stream, and the server sends what came meanwhile.
//! What the server will not send again, such as who is in each room and
//! which contacts are online, is saved here with the stream.

use std::collections::HashMap;
use std::path::PathBuf;

use caelum_core::{AccountId, Presence as Availability, Storage};
use serde::{Deserialize, Serialize};
use tokio_xmpp::jid::BareJid;
use tokio_xmpp::parsers::muc::user::Affiliation;

use crate::Session;
use crate::connection::SavedStream;

/// A session left to the server, and what the next run needs of it.
#[derive(Serialize, Deserialize)]
pub(crate) struct SavedSession {
    pub(crate) stream: SavedStream,
    rooms: Vec<SavedOccupancy>,
    contacts: Vec<SavedContact>,
}

/// A room the session is in.
#[derive(Serialize, Deserialize)]
struct SavedOccupancy {
    jid: String,
    /// Occupants by nickname, with their address when the room shows it.
    occupants: Vec<(String, Option<String>)>,
    /// Their ranks as power levels.
    #[serde(default)]
    powers: Vec<(String, i64)>,
    /// Those who may only read.
    #[serde(default)]
    visitors: Vec<String>,
    /// Occupants' ids, by nickname.
    #[serde(default)]
    ids: Vec<(String, String)>,
    affiliation: String,
    moderator: bool,
    subject: Option<String>,
    /// What the room is like, needed before its details arrive again:
    /// messages replayed on resuming notify by it.
    #[serde(default)]
    private: bool,
    #[serde(default)]
    members_only: bool,
    #[serde(default)]
    moderated: bool,
    #[serde(default)]
    occupant_ids: bool,
    #[serde(default)]
    own_occupant_id: Option<String>,
    /// The Message Moderation namespace the room takes.
    #[serde(default)]
    moderate: Option<String>,
}

/// A contact's available resources.
#[derive(Serialize, Deserialize)]
struct SavedContact {
    jid: String,
    resources: Vec<(String, String)>,
    /// Status messages, by resource.
    #[serde(default)]
    statuses: Vec<(String, String)>,
}

fn session_path(storage: &Storage, account: &AccountId) -> Option<PathBuf> {
    storage
        .account_dir(account)
        .ok()
        .map(|d| d.join("xmpp-session.json"))
}

/// The resource the account binds: the same in every run, so that a new
/// session replaces one an earlier run left when it cannot be resumed,
/// rather than leaving it to wake the app until it times out. Account ids
/// end in random digits, which tell this device's sessions apart.
pub(crate) fn resource(account: &AccountId) -> String {
    let id = account.0.as_str();
    let start = id.char_indices().rev().nth(7).map_or(0, |(i, _)| i);
    format!("Vireo.{}", &id[start..])
}

/// The id servers know this client by (XEP-0388): the same in every run, as
/// tokens are given for it. Made from the account's id, and so different on
/// every device and after signing in anew.
pub(crate) fn client_id(account: &AccountId) -> String {
    use tokio_xmpp::parsers::hashes::Algo;
    let hash = crate::sharing::hash(account.0.as_bytes(), &Algo::Sha_256);
    let mut bytes = [0; 16];
    if let Some(hash) = hash {
        bytes.copy_from_slice(&hash.hash[..16]);
    }
    // The form of a random UUID (RFC 9562, version 4).
    bytes[6] = bytes[6] & 0x0f | 0x40;
    bytes[8] = bytes[8] & 0x3f | 0x80;
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    )
}

/// Takes the session an earlier run left. Only once: if this run cannot
/// resume it, the next one must not try with the same count either.
pub(crate) fn take_saved(storage: &Storage, account: &AccountId) -> Option<SavedSession> {
    let path = session_path(storage, account)?;
    let bytes = caelum_core::fs::read(&path).ok()?;
    if let Err(e) = caelum_core::fs::remove_file(&path) {
        log::warn!("forgetting the saved session: {e}");
    }
    serde_json::from_slice(&bytes).ok()
}

fn affiliation_name(affiliation: &Affiliation) -> &'static str {
    match affiliation {
        Affiliation::Owner => "owner",
        Affiliation::Admin => "admin",
        Affiliation::Member => "member",
        Affiliation::Outcast => "outcast",
        Affiliation::None => "none",
    }
}

fn affiliation_from(name: &str) -> Affiliation {
    match name {
        "owner" => Affiliation::Owner,
        "admin" => Affiliation::Admin,
        "member" => Affiliation::Member,
        "outcast" => Affiliation::Outcast,
        _ => Affiliation::None,
    }
}

fn availability_name(availability: Availability) -> &'static str {
    match availability {
        Availability::Online => "online",
        Availability::Away => "away",
        Availability::Busy => "busy",
        Availability::Offline => "offline",
    }
}

fn availability_from(name: &str) -> Availability {
    match name {
        "online" => Availability::Online,
        "away" => Availability::Away,
        "busy" => Availability::Busy,
        _ => Availability::Offline,
    }
}

impl Session {
    /// Whether stopping leaves the session to the server: when a push can
    /// wake the app for it, and the server can resume it.
    pub(crate) fn should_hibernate(&mut self) -> bool {
        self.push_registered() && self.client.resumption().is_some()
    }

    /// Saves what the next run needs to take up the session.
    pub(crate) fn save_session(&mut self) {
        // Never online in this run: what the earlier run left still holds.
        if let Some(saved) = self.saved_session.take() {
            self.write_session(&saved);
            return;
        }
        let Some(stream) = self.client.resumption() else {
            return;
        };
        let rooms = self
            .rooms
            .iter()
            .filter(|(_, room)| room.joined)
            .map(|(jid, room)| SavedOccupancy {
                jid: jid.to_string(),
                occupants: room
                    .occupants
                    .iter()
                    .map(|(nick, real)| (nick.clone(), real.as_ref().map(|j| j.to_string())))
                    .collect(),
                powers: room.powers.iter().map(|(n, p)| (n.clone(), *p)).collect(),
                visitors: room.visitors.iter().cloned().collect(),
                ids: room
                    .ids
                    .iter()
                    .map(|(n, id)| (n.clone(), id.clone()))
                    .collect(),
                affiliation: affiliation_name(&room.affiliation).to_owned(),
                moderator: room.moderator,
                subject: room.subject.clone(),
                private: room.private,
                members_only: room.members_only,
                moderated: room.moderated,
                occupant_ids: room.occupant_ids,
                own_occupant_id: room.own_occupant_id.clone(),
                moderate: room.moderate.map(str::to_owned),
            })
            .collect();
        let contacts = self
            .resources
            .iter()
            .map(|(jid, resources)| SavedContact {
                jid: jid.to_string(),
                resources: resources
                    .iter()
                    .map(|(r, a)| (r.clone(), availability_name(*a).to_owned()))
                    .collect(),
                statuses: self
                    .statuses
                    .get(jid)
                    .map(|s| s.iter().map(|(r, t)| (r.clone(), t.clone())).collect())
                    .unwrap_or_default(),
            })
            .collect();
        self.write_session(&SavedSession {
            stream,
            rooms,
            contacts,
        });
    }

    fn write_session(&self, saved: &SavedSession) {
        let Some(path) = session_path(&self.ctx.storage, &self.ctx.account) else {
            return;
        };
        if let Err(e) = serde_json::to_vec(saved)
            .map_err(anyhow::Error::from)
            .and_then(|b| caelum_core::fs::write(path, b).map_err(Into::into))
        {
            log::error!("saving the session: {e:#}");
        }
    }

    /// Stopping ends the session: nothing is left to resume.
    pub(crate) fn forget_session(&self) {
        if let Some(path) = session_path(&self.ctx.storage, &self.ctx.account) {
            let _ = caelum_core::fs::remove_file(path);
        }
    }

    /// The stream an earlier run left was resumed: take up where it was.
    /// The server sends what came since, on top of this.
    pub(crate) fn restore_session(&mut self, saved: SavedSession) {
        for occupancy in saved.rooms {
            let Ok(jid) = BareJid::new(&occupancy.jid) else {
                continue;
            };
            let Some(room) = self.rooms.get_mut(&jid) else {
                continue;
            };
            room.joined = true;
            room.occupants = occupancy
                .occupants
                .into_iter()
                .map(|(nick, real)| (nick, real.and_then(|j| BareJid::new(&j).ok())))
                .collect();
            room.powers = occupancy.powers.into_iter().collect();
            room.visitors = occupancy.visitors.into_iter().collect();
            room.ids = occupancy.ids.into_iter().collect();
            room.affiliation = affiliation_from(&occupancy.affiliation);
            room.moderator = occupancy.moderator;
            room.subject = occupancy.subject;
            room.private = occupancy.private;
            room.members_only = occupancy.members_only;
            room.moderated = occupancy.moderated;
            room.occupant_ids = occupancy.occupant_ids;
            room.own_occupant_id = occupancy.own_occupant_id;
            room.moderate = [crate::parse::NS_MODERATE, crate::parse::NS_MODERATE_0]
                .into_iter()
                .find(|ns| occupancy.moderate.as_deref() == Some(*ns));
            self.update_room(&jid);
        }
        for contact in saved.contacts {
            let Ok(jid) = BareJid::new(&contact.jid) else {
                continue;
            };
            let resources: HashMap<String, Availability> = contact
                .resources
                .into_iter()
                .map(|(r, a)| (r, availability_from(&a)))
                .collect();
            self.statuses
                .insert(jid.clone(), contact.statuses.into_iter().collect());
            self.resources.insert(jid, resources);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resources_stay_the_same_per_account() {
        let account = AccountId("xmpp-18f07b07d52c0e5a".into());
        assert_eq!(resource(&account), "Vireo.d52c0e5a");
        assert_eq!(resource(&AccountId("x".into())), "Vireo.x");
    }

    #[test]
    fn client_ids_stay_the_same_per_account() {
        let id = client_id(&AccountId("xmpp-1".into()));
        assert_eq!(id, client_id(&AccountId("xmpp-1".into())));
        assert_ne!(id, client_id(&AccountId("xmpp-2".into())));
        assert_eq!((id.len(), id.as_bytes()[14]), (36, b'4'));
    }

    #[test]
    fn names_round_trip() {
        for a in [
            Affiliation::Owner,
            Affiliation::Admin,
            Affiliation::Member,
            Affiliation::Outcast,
            Affiliation::None,
        ] {
            assert_eq!(affiliation_from(affiliation_name(&a)), a);
        }
        for a in [
            Availability::Online,
            Availability::Away,
            Availability::Busy,
            Availability::Offline,
        ] {
            assert_eq!(availability_from(availability_name(a)), a);
        }
    }
}
