// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Pictures of contacts, rooms and the user: User Avatar (XEP-0084)
//! through PEP, vCard-based avatars (XEP-0153) for clients that publish
//! only those, and the vCard of rooms that announce a picture (XEP-0486).
//!
//! A picture is known by the SHA-1 hash of its content, which is also the
//! key the UI loads it with. A downloaded picture must match its hash
//! before it is kept, so that nobody can make another's picture show
//! something else.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use base64::Engine as _;
use caelum_core::{AccountEvent, MediaEvent, RoomEvent};
use serde::{Deserialize, Serialize};
use sha1::{Digest as _, Sha1};
use tokio::sync::oneshot;
use tokio_xmpp::jid::{BareJid, Jid};
use tokio_xmpp::minidom::Element;
use tokio_xmpp::minidom::rxml::xml_ncname;
use tokio_xmpp::parsers::avatar::Metadata;
use tokio_xmpp::parsers::iq::Iq;
use tokio_xmpp::parsers::message::Message as XmppMessage;
use tokio_xmpp::parsers::ns;
use tokio_xmpp::parsers::presence::Presence;
use tokio_xmpp::parsers::stanza_error::StanzaError;
use tokio_xmpp::parsers::vcard_update::VCardUpdate;

use crate::Session;

/// Asks the server to push contacts' avatar metadata (XEP-0084 §4.3).
pub const METADATA_NOTIFY: &str = "urn:xmpp:avatar:metadata+notify";
/// The room information field with the hash of a room's picture (XEP-0486).
pub const ROOM_AVATAR_FIELD: &str = "muc#roominfo_avatarhash";
/// Largest picture accepted, in bytes.
const MAX_SIZE: usize = 1024 * 1024;

/// Where a picture comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Source {
    /// A PEP node (XEP-0084).
    Pep,
    /// The vCard (XEP-0153, XEP-0486).
    VCard,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Known {
    pub hash: String,
    pub source: Source,
}

/// A picture being downloaded.
pub enum AvatarIq {
    Data(String),
    VCard(String),
}

impl AvatarIq {
    fn hash(&self) -> &str {
        match self {
            Self::Data(hash) | Self::VCard(hash) => hash,
        }
    }
}

#[derive(Default)]
pub struct AvatarSession {
    /// The picture of each contact, room and of the user.
    pub known: HashMap<BareJid, Known>,
    pub iqs: HashMap<String, AvatarIq>,
    /// Pictures being downloaded, by hash.
    fetching: HashSet<String>,
    /// Pictures asked for while offline, fetched once online.
    waiting: HashSet<String>,
    /// Who else waits for a picture's content, by hash (see
    /// [`Session::picture`]).
    wanted: HashMap<String, Vec<oneshot::Sender<Vec<u8>>>>,
    /// The hash of the picture in the user's own vCard, or that it has
    /// none, where Vireo looks after it (see `own_vcard`).
    pub in_vcard: Option<Option<String>>,
}

#[derive(Serialize, Deserialize)]
struct Saved {
    jid: String,
    #[serde(flatten)]
    known: Known,
}

/// Whether `key` is a SHA-1 hash in hex, as picture keys are.
pub fn is_hash(key: &str) -> bool {
    key.len() == 40 && key.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The hash of `bytes` in lowercase hex.
pub fn sha1_hex(bytes: &[u8]) -> String {
    Sha1::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The picture a metadata item announces: the PNG every publisher must
/// offer (XEP-0084 §4.2.1), else any stored in the data node. `None` for
/// a metadata item that says there is no picture.
pub fn chosen_hash(metadata: &Metadata) -> Option<String> {
    let stored = || metadata.infos.iter().filter(|info| info.url.is_none());
    stored()
        .find(|info| info.type_ == "image/png")
        .or_else(|| stored().next())
        .filter(|info| info.bytes as usize <= MAX_SIZE)
        .map(|info| info.id.to_hex().to_ascii_lowercase())
}

/// The picture of a vCard, if it has one.
pub fn vcard_photo(vcard: &Element) -> Option<Vec<u8>> {
    let binval = vcard
        .get_child("PHOTO", ns::VCARD)?
        .get_child("BINVAL", ns::VCARD)?
        .text();
    let clean: String = binval.split_whitespace().collect();
    base64::engine::general_purpose::STANDARD
        .decode(clean)
        .ok()
        .filter(|bytes| !bytes.is_empty())
}

impl Session {
    fn avatars_path(&self) -> Option<PathBuf> {
        self.ctx
            .storage
            .account_dir(&self.ctx.account)
            .ok()
            .map(|d| d.join("xmpp-avatars.json"))
    }

    fn avatar_file(&self, hash: &str) -> Option<PathBuf> {
        let dir = self.ctx.storage.account_dir(&self.ctx.account).ok()?;
        Some(dir.join("avatars").join(hash))
    }

    /// The content of a picture downloaded or published before.
    pub(crate) fn kept_avatar(&self, hash: &str) -> Option<Vec<u8>> {
        caelum_core::fs::read(self.avatar_file(hash)?).ok()
    }

    /// Keeps a picture's content on this device.
    pub(crate) fn keep_avatar(&self, hash: &str, bytes: &[u8]) {
        let Some(path) = self.avatar_file(hash) else {
            return;
        };
        let saved = path
            .parent()
            .map(caelum_core::fs::create_dir_all)
            .transpose()
            .and_then(|_| caelum_core::fs::write(&path, bytes));
        if let Err(e) = saved {
            log::warn!("caching a picture: {e}");
        }
    }

    pub(crate) fn load_avatars(&mut self) {
        let saved: Vec<Saved> = self
            .avatars_path()
            .and_then(|p| caelum_core::fs::read(p).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        for saved in saved {
            if let Ok(jid) = BareJid::new(&saved.jid)
                && is_hash(&saved.known.hash)
            {
                self.avatars.known.insert(jid, saved.known);
            }
        }
        if let Some(own) = self.avatars.known.get(&self.own) {
            self.ctx
                .events
                .send(AccountEvent::OwnAvatar(Some(own.hash.clone())));
        }
    }

    fn save_avatars(&self) {
        let saved: Vec<Saved> = self
            .avatars
            .known
            .iter()
            .map(|(jid, known)| Saved {
                jid: jid.to_string(),
                known: known.clone(),
            })
            .collect();
        if let Some(path) = self.avatars_path()
            && let Err(e) = serde_json::to_vec(&saved)
                .map_err(anyhow::Error::from)
                .and_then(|b| caelum_core::fs::write(path, b).map_err(Into::into))
        {
            log::error!("saving avatars: {e:#}");
        }
    }

    /// The key of the picture of `jid`, if it has one.
    pub(crate) fn avatar_of(&self, jid: &BareJid) -> Option<String> {
        self.avatars.known.get(jid).map(|k| k.hash.clone())
    }

    /// Handles a pushed avatar metadata item; `true` if it was one.
    pub(crate) fn on_avatar_event(&mut self, message: &XmppMessage) -> bool {
        let Some(items) = message
            .payloads
            .iter()
            .find(|p| p.is("event", ns::PUBSUB_EVENT))
            .and_then(|event| event.get_child("items", ns::PUBSUB_EVENT))
            .filter(|items| items.attr("node") == Some(ns::AVATAR_METADATA))
        else {
            return false;
        };
        let from = message
            .from
            .as_ref()
            .map(Jid::to_bare)
            .unwrap_or_else(|| self.own.clone());
        let metadata = items
            .children()
            .find(|c| c.is("item", ns::PUBSUB_EVENT))
            .and_then(|item| item.children().next())
            .and_then(|m| Metadata::try_from(m.clone()).ok());
        // An empty item, or a retraction, says there is no picture.
        let hash = metadata.as_ref().and_then(chosen_hash);
        let known = hash.map(|hash| Known {
            hash,
            source: Source::Pep,
        });
        self.set_avatar(&from, known, true);
        true
    }

    /// Reads the vCard picture hash a contact's presence announces.
    pub(crate) fn on_vcard_update(&mut self, from: &BareJid, presence: &Presence) {
        let Some(update) = presence
            .payloads
            .iter()
            .find(|p| p.is("x", ns::VCARD_UPDATE))
            .and_then(|x| VCardUpdate::try_from(x.clone()).ok())
        else {
            return;
        };
        // No <photo/> at all: the client has not loaded its vCard yet.
        let Some(photo) = update.photo else {
            return;
        };
        let known = photo.data.map(|hash| Known {
            hash: hash.iter().map(|b| format!("{b:02x}")).collect(),
            source: Source::VCard,
        });
        self.set_avatar(from, known, false);
    }

    /// The room said what picture it has, if any (XEP-0486).
    pub(crate) fn set_room_avatar(&mut self, room: &BareJid, hash: Option<String>) {
        let known = hash
            .map(|h| h.trim().to_ascii_lowercase())
            .filter(|h| is_hash(h))
            .map(|hash| Known {
                hash,
                source: Source::VCard,
            });
        self.set_avatar(room, known, true);
    }

    /// Records the picture of `jid` and shows the change. A vCard picture
    /// does not replace a PEP one, which clients keep current, unless
    /// `authoritative`.
    fn set_avatar(&mut self, jid: &BareJid, known: Option<Known>, authoritative: bool) {
        let current = self.avatars.known.get(jid);
        if !authoritative && current.is_some_and(|c| c.source == Source::Pep) {
            return;
        }
        if current == known.as_ref() {
            return;
        }
        match known {
            Some(known) => self.avatars.known.insert(jid.clone(), known),
            None => self.avatars.known.remove(jid),
        };
        self.save_avatars();
        self.avatar_changed(jid);
    }

    fn avatar_changed(&mut self, jid: &BareJid) {
        let avatar = self.avatar_of(jid);
        self.refresh_sender_avatars(jid, avatar.as_deref());
        if *jid == self.own {
            self.ctx.events.send(AccountEvent::OwnAvatar(avatar));
        } else if self.rooms.contains_key(jid) {
            let conversation = self.room_conversation(jid);
            self.ctx
                .events
                .send(RoomEvent::ConversationUpserted(conversation));
        } else if let Some(entry) = self.roster.get_mut(jid) {
            entry.avatar = avatar;
            self.ctx
                .events
                .send(RoomEvent::ConversationUpserted(entry.clone()));
        }
    }

    /// Shows `jid`'s new picture beside the messages they sent.
    fn refresh_sender_avatars(&mut self, jid: &BareJid, avatar: Option<&str>) {
        let conversations: Vec<BareJid> = self.timelines.conversations().cloned().collect();
        for conversation in conversations {
            let messages = if *jid == self.own {
                self.timelines
                    .set_sender_avatar(&conversation, |m| m.own, avatar)
            } else if self.rooms.contains_key(&conversation) {
                let nicks: Vec<String> = self.rooms[&conversation]
                    .occupants
                    .iter()
                    .filter(|(_, real)| real.as_ref() == Some(jid))
                    .map(|(nick, _)| format!("{conversation}/{nick}"))
                    .collect();
                if nicks.is_empty() {
                    continue;
                }
                self.timelines.set_sender_avatar(
                    &conversation,
                    |m| !m.own && nicks.contains(&m.sender_id),
                    avatar,
                )
            } else if conversation == *jid {
                self.timelines
                    .set_sender_avatar(&conversation, |m| !m.own, avatar)
            } else {
                continue;
            };
            self.show_messages(&conversation, messages);
        }
    }

    /// Answers `FetchAvatar`: from the disk cache, or from whoever has the
    /// picture.
    pub(crate) async fn fetch_avatar(&mut self, hash: String) -> Result<()> {
        if !is_hash(&hash) {
            self.avatar_failed(hash, "not a picture of this account");
            return Ok(());
        }
        if let Some(path) = self.avatar_file(&hash)
            && let Ok(bytes) = caelum_core::fs::read(&path)
        {
            self.ctx.events.send(MediaEvent::Avatar {
                key: hash,
                result: Ok(Arc::new(bytes)),
            });
            return Ok(());
        }
        if self.avatars.fetching.contains(&hash) {
            return Ok(());
        }
        if !self.online {
            self.avatars.waiting.insert(hash);
            return Ok(());
        }
        let Some((jid, source)) = self
            .avatars
            .known
            .iter()
            .find(|(_, known)| known.hash == hash)
            .map(|(jid, known)| (jid.clone(), known.source))
        else {
            self.avatar_failed(hash, "nobody has that picture any more");
            return Ok(());
        };
        let id = self.next_id("avatar");
        let to = (jid != self.own).then(|| Jid::from(jid.clone()));
        let (payload, kind) = match source {
            Source::Pep => (data_request(&hash), AvatarIq::Data(hash.clone())),
            Source::VCard => (
                Element::builder("vCard", ns::VCARD).build(),
                AvatarIq::VCard(hash.clone()),
            ),
        };
        let iq = Iq::Get {
            from: None,
            to,
            id: id.clone(),
            payload,
        };
        self.avatars.fetching.insert(hash.clone());
        self.avatars.iqs.insert(id.clone(), kind);
        if self.send(iq.into()).await.is_err() {
            // Offline: try again once the stream is back.
            self.avatars.iqs.remove(&id);
            self.avatars.fetching.remove(&hash);
            self.avatars.waiting.insert(hash);
        }
        Ok(())
    }

    /// The content of the picture `hash`, once it is there. The sender goes
    /// if it cannot be had.
    pub(crate) async fn picture(&mut self, hash: String) -> Result<oneshot::Receiver<Vec<u8>>> {
        let (tx, picture) = oneshot::channel();
        if let Some(path) = self.avatar_file(&hash).filter(|_| is_hash(&hash))
            && let Ok(bytes) = caelum_core::fs::read(path)
        {
            let _ = tx.send(bytes);
            return Ok(picture);
        }
        let wanted = self.avatars.wanted.entry(hash.clone()).or_default();
        // Offline, those who asked earlier may have given up.
        wanted.retain(|tx| !tx.is_closed());
        wanted.push(tx);
        self.fetch_avatar(hash).await?;
        Ok(picture)
    }

    /// Fetches the pictures asked for while offline.
    pub(crate) async fn fetch_waiting_avatars(&mut self) -> Result<()> {
        for hash in std::mem::take(&mut self.avatars.waiting) {
            self.fetch_avatar(hash).await?;
        }
        Ok(())
    }

    pub(crate) fn on_avatar_iq(
        &mut self,
        kind: AvatarIq,
        result: Result<Option<Element>, StanzaError>,
    ) {
        let hash = kind.hash().to_owned();
        self.avatars.fetching.remove(&hash);
        let payload = match result {
            Ok(Some(payload)) => payload,
            Ok(None) => return self.avatar_failed(hash, "the picture is empty"),
            Err(e) => {
                let reason = e
                    .texts
                    .values()
                    .next()
                    .cloned()
                    .unwrap_or_else(|| format!("{:?}", e.defined_condition));
                return self.avatar_failed(hash, &reason);
            }
        };
        let bytes = match kind {
            AvatarIq::Data(_) => payload
                .get_child("items", ns::PUBSUB)
                .and_then(|items| items.children().find(|c| c.is("item", ns::PUBSUB)))
                .and_then(|item| item.get_child("data", ns::AVATAR_DATA))
                .and_then(|data| {
                    let clean: String = data.text().split_whitespace().collect();
                    base64::engine::general_purpose::STANDARD.decode(clean).ok()
                }),
            AvatarIq::VCard(_) => vcard_photo(&payload),
        };
        let Some(bytes) = bytes.filter(|b| b.len() <= MAX_SIZE) else {
            return self.avatar_failed(hash, "the picture could not be read");
        };
        if sha1_hex(&bytes) != hash {
            return self.avatar_failed(hash, "the picture does not match its hash");
        }
        self.keep_avatar(&hash, &bytes);
        for wanted in self.avatars.wanted.remove(&hash).unwrap_or_default() {
            let _ = wanted.send(bytes.clone());
        }
        self.ctx.events.send(MediaEvent::Avatar {
            key: hash,
            result: Ok(Arc::new(bytes)),
        });
    }

    fn avatar_failed(&mut self, hash: String, reason: &str) {
        self.avatars.wanted.remove(&hash);
        log::debug!("avatar {hash}: {reason}");
        self.ctx.events.send(MediaEvent::Avatar {
            key: hash,
            result: Err(reason.to_owned()),
        });
    }
}

/// Asks for one picture of a PEP data node, by its hash.
fn data_request(hash: &str) -> Element {
    Element::builder("pubsub", ns::PUBSUB)
        .append(
            Element::builder("items", ns::PUBSUB)
                .attr(xml_ncname!("node").into(), ns::AVATAR_DATA)
                .append(
                    Element::builder("item", ns::PUBSUB)
                        .attr(xml_ncname!("id").into(), hash)
                        .build(),
                )
                .build(),
        )
        .build()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metadata_prefers_the_stored_png() {
        let xml = "<metadata xmlns='urn:xmpp:avatar:metadata'>\
            <info bytes='12345' id='111f4b3c50d7b0df729d299bc6f8e9ef9066971f' \
                type='image/jpeg' url='https://example.org/a.jpg'/>\
            <info bytes='23456' id='222F4B3C50D7B0DF729D299BC6F8E9EF9066971F' type='image/webp'/>\
            <info bytes='34567' id='333f4b3c50d7b0df729d299bc6f8e9ef9066971f' type='image/png'/>\
            </metadata>";
        let metadata = Metadata::try_from(xml.parse::<Element>().unwrap()).unwrap();
        assert_eq!(
            chosen_hash(&metadata).as_deref(),
            Some("333f4b3c50d7b0df729d299bc6f8e9ef9066971f")
        );
        let empty: Element = "<metadata xmlns='urn:xmpp:avatar:metadata'/>"
            .parse()
            .unwrap();
        assert_eq!(chosen_hash(&Metadata::try_from(empty).unwrap()), None);
    }

    #[test]
    fn vcard_pictures_are_decoded() {
        let xml = "<vCard xmlns='vcard-temp'><FN>A</FN><PHOTO><TYPE>image/png</TYPE>\
            <BINVAL>aGVs\n bG8=</BINVAL></PHOTO></vCard>";
        assert_eq!(
            vcard_photo(&xml.parse().unwrap()).as_deref(),
            Some(&b"hello"[..])
        );
        let without: Element = "<vCard xmlns='vcard-temp'><FN>A</FN></vCard>"
            .parse()
            .unwrap();
        assert_eq!(vcard_photo(&without), None);
        assert_eq!(
            sha1_hex(b"hello"),
            "aaf4c61ddcc5e8a2dabede0f3b482cd9aea9434d"
        );
        assert!(is_hash("aaf4c61ddcc5e8a2dabede0f3b482cd9aea9434d"));
        assert!(!is_hash("../../etc/passwd"));
    }
}
