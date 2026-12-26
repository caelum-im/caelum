// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! The user's own availability and status message (RFC 6121 §4.7), and the
//! status messages contacts give with theirs.
//!
//! The server shares the user's presence with their contacts; rooms get it
//! as directed presence, so each joined room is sent it again when it
//! changes. The choice is kept on this device, as XMPP servers forget it
//! when the session ends.

use std::path::PathBuf;

use anyhow::{Result, bail};
use caelum_core::{AccountEvent, OwnPresence, Presence as Availability};
use serde::{Deserialize, Serialize};
use tokio_xmpp::jid::BareJid;
use tokio_xmpp::parsers::caps::{self, Caps};
use tokio_xmpp::parsers::disco::DiscoInfoResult;
use tokio_xmpp::parsers::hashes::Algo;
use tokio_xmpp::parsers::presence::{Presence, Show};

use crate::{CAPS_NODE, Session, disco_info};

/// The longest status message sent, in characters.
const MAX_STATUS: usize = 500;

/// The availability the user chose, as saved.
#[derive(Serialize, Deserialize)]
struct Saved {
    show: String,
    #[serde(default)]
    status: Option<String>,
}

impl Session {
    fn own_presence_path(&self) -> Option<PathBuf> {
        self.ctx
            .storage
            .account_dir(&self.ctx.account)
            .ok()
            .map(|d| d.join("xmpp-presence.json"))
    }

    /// Reads the availability the user chose in an earlier run, and tells
    /// the UI.
    pub(crate) fn load_own_presence(&mut self) {
        let saved: Option<Saved> = self
            .own_presence_path()
            .and_then(|p| caelum_core::fs::read(p).ok())
            .and_then(|b| serde_json::from_slice(&b).ok());
        if let Some(saved) = saved {
            self.own_presence = OwnPresence {
                presence: match saved.show.as_str() {
                    "away" => Availability::Away,
                    "dnd" => Availability::Busy,
                    _ => Availability::Online,
                },
                status: saved.status.filter(|s| !s.trim().is_empty()),
            };
        }
        self.ctx
            .events
            .send(AccountEvent::OwnPresence(self.own_presence.clone()));
    }

    fn save_own_presence(&self) {
        let saved = Saved {
            show: match self.own_presence.presence {
                Availability::Away => "away",
                Availability::Busy => "dnd",
                Availability::Online | Availability::Offline => "online",
            }
            .to_owned(),
            status: self.own_presence.status.clone(),
        };
        if let Some(path) = self.own_presence_path()
            && let Err(e) = serde_json::to_vec(&saved)
                .map_err(anyhow::Error::from)
                .and_then(|b| caelum_core::fs::write(path, b).map_err(Into::into))
        {
            log::error!("saving the availability: {e:#}");
        }
    }

    /// The user's available presence: what they chose, and our entity
    /// capabilities (XEP-0115), so the server pushes the PEP nodes we ask
    /// for with "+notify", such as OMEMO device lists.
    pub(crate) fn own_available(&self) -> Presence {
        let mut presence =
            match caps::hash_caps(&verification_string(&disco_info(None)), Algo::Sha_1) {
                Ok(hash) => Presence::available().with_payload(Caps::new(CAPS_NODE, hash)),
                Err(_) => Presence::available(),
            };
        self.dress(&mut presence);
        presence
    }

    /// Adds the user's availability, status message and, for older clients,
    /// picture to a presence.
    pub(crate) fn dress(&self, presence: &mut Presence) {
        presence.show = match self.own_presence.presence {
            Availability::Away => Some(Show::Away),
            Availability::Busy => Some(Show::Dnd),
            Availability::Online | Availability::Offline => None,
        };
        if let Some(status) = &self.own_presence.status {
            presence.set_status("", status.clone());
        }
        self.name_photo(presence);
    }

    /// Sets the user's availability and status message, for their contacts
    /// and every room they are in.
    pub(crate) async fn set_presence(&mut self, own: OwnPresence) -> Result<()> {
        if own.presence == Availability::Offline {
            // Unavailable presence would end the session's delivery of
            // messages: XMPP has no invisibility without XEP-0186.
            bail!("XMPP accounts cannot be invisible");
        }
        let status = own
            .status
            .map(|s| s.trim().chars().take(MAX_STATUS).collect::<String>())
            .filter(|s| !s.is_empty());
        self.own_presence = OwnPresence {
            presence: own.presence,
            status,
        };
        self.save_own_presence();
        self.ctx
            .events
            .send(AccountEvent::OwnPresence(self.own_presence.clone()));
        if !self.ever_online {
            // The next stream starts with it.
            return Ok(());
        }
        self.send_own_presence().await
    }

    /// Tells the user's contacts, and every room they are in, their presence
    /// as it is now.
    pub(crate) async fn send_own_presence(&mut self) -> Result<()> {
        let presence = self.own_available();
        self.send(presence.clone().into()).await?;
        let occupants: Vec<_> = self
            .rooms
            .iter()
            .filter(|(_, room)| room.joined)
            .filter_map(|(jid, room)| jid.with_resource_str(&room.nick).ok())
            .collect();
        for occupant in occupants {
            self.send(presence.clone().with_to(occupant).into()).await?;
        }
        Ok(())
    }

    /// A contact's status message: that of their most available resource
    /// that gives one.
    pub(crate) fn contact_status_text(&self, jid: &BareJid) -> Option<String> {
        let statuses = self.statuses.get(jid)?;
        let resources = self.resources.get(jid)?;
        resources
            .iter()
            .filter_map(|(resource, available)| Some((available, statuses.get(resource)?)))
            .max_by_key(|(available, _)| **available)
            .map(|(_, status)| status.clone())
    }
}

/// What entity capabilities hash of this client's service discovery info
/// (XEP-0115 §5.1), which has no forms. xmpp-parsers' own gets the order
/// wrong where one feature starts with another, and a server drops
/// capabilities whose hash it cannot reproduce, and with them every
/// "+notify".
fn verification_string(info: &DiscoInfoResult) -> Vec<u8> {
    let mut identities: Vec<String> = info
        .identities
        .iter()
        .map(|i| {
            let lang = i.lang.as_deref().unwrap_or_default();
            let name = i.name.as_deref().unwrap_or_default();
            format!("{}/{}/{lang}/{name}", i.category, i.type_)
        })
        .collect();
    identities.sort();
    let mut string = String::new();
    for item in identities.iter().chain(&info.features) {
        string.push_str(item);
        string.push('<');
    }
    string.into_bytes()
}

/// The status message of a presence, in the user's language if given, else
/// the first one.
pub(crate) fn status_of(presence: &Presence) -> Option<String> {
    presence
        .statuses
        .get("")
        .or_else(|| presence.statuses.values().next())
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio_xmpp::parsers::disco::Identity;

    #[test]
    fn capabilities_order_features_that_start_alike() {
        let info = DiscoInfoResult {
            node: None,
            identities: vec![Identity::new("client", "pc", "en", "Vireo")],
            features: ["b", "a:0#more", "a:0"].map(String::from).into(),
            extensions: vec![],
        };
        assert_eq!(
            verification_string(&info),
            b"client/pc/en/Vireo<a:0<a:0#more<b<"
        );
    }
}
