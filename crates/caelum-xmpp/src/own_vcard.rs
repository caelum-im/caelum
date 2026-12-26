// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! The user's picture for clients that know only pictures in vCards
//! (vCard-Based Avatars, XEP-0153). Some servers keep the vCard and the
//! picture Vireo publishes (XEP-0084) the same (XEP-0398); on the others
//! Vireo puts the picture into the vCard itself, leaving the rest of it as
//! it is, and names it in the user's presence.

use std::path::PathBuf;

use anyhow::Result;
use base64::Engine as _;
use tokio_xmpp::minidom::Element;
use tokio_xmpp::parsers::ns;
use tokio_xmpp::parsers::presence::Presence;
use tokio_xmpp::parsers::stanza_error::{DefinedCondition, StanzaError};
use tokio_xmpp::parsers::vcard_update::VCardUpdate;

use crate::account::AccountIq;
use crate::avatar::{Source, is_hash, sha1_hex, vcard_photo};
use crate::{Session, reason};

/// What the vCard's picture is to become.
pub enum Photo {
    /// The published one if the vCard has none. One that is there may be
    /// newer, from a client that knows only vCards.
    Fill,
    /// This PNG, or none.
    Set(Option<Vec<u8>>),
}

/// The vCard with another picture, or none, and everything else it had.
fn with_photo(mut vcard: Element, png: Option<&[u8]>) -> Element {
    while vcard.remove_child("PHOTO", ns::VCARD).is_some() {}
    if let Some(png) = png {
        let text = |name: &str, text: &str| Element::builder(name, ns::VCARD).append(text).build();
        vcard.append_child(
            Element::builder("PHOTO", ns::VCARD)
                .append(text("TYPE", "image/png"))
                .append(text(
                    "BINVAL",
                    &base64::engine::general_purpose::STANDARD.encode(png),
                ))
                .build(),
        );
    }
    vcard
}

/// The presence payload naming the vCard's picture, or saying that it has
/// none.
fn update(hash: Option<&str>) -> Element {
    let mut photo = Element::builder("photo", ns::VCARD_UPDATE);
    if let Some(hash) = hash {
        photo = photo.append(hash);
    }
    Element::builder("x", ns::VCARD_UPDATE)
        .append(photo.build())
        .build()
}

impl Session {
    /// Holds the hash of the vCard's picture as last announced, or nothing
    /// where it has none.
    fn vcard_photo_path(&self) -> Option<PathBuf> {
        let dir = self.ctx.storage.account_dir(&self.ctx.account).ok()?;
        Some(dir.join("xmpp-vcard-picture"))
    }

    /// Reads what an earlier run announced, so that presence says the same
    /// until the vCard is looked at again.
    pub(crate) fn load_vcard_photo(&mut self) {
        self.avatars.in_vcard = self
            .vcard_photo_path()
            .and_then(|path| caelum_core::fs::read(path).ok())
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .map(|hash| Some(hash).filter(|hash| is_hash(hash)));
    }

    /// Adds the picture of the vCard to the user's presence, once known.
    pub(crate) fn name_photo(&self, presence: &mut Presence) {
        if let Some(hash) = &self.avatars.in_vcard {
            presence.payloads.push(update(hash.as_deref()));
        }
    }

    /// The server said whether it looks after the vCard.
    pub(crate) async fn vcard_stream_started(&mut self) -> Result<()> {
        match self.account.converts_pictures {
            Some(false) => self.change_vcard_photo(Photo::Fill).await,
            // It names the picture in our presence too (XEP-0398 §3).
            Some(true) => {
                self.avatars.in_vcard = None;
                if let Some(path) = self.vcard_photo_path() {
                    let _ = caelum_core::fs::remove_file(path);
                }
                Ok(())
            }
            None => Ok(()),
        }
    }

    /// Changes the picture in the user's vCard, where the server does not:
    /// asks for the vCard first, to keep the rest of it.
    pub(crate) async fn change_vcard_photo(&mut self, photo: Photo) -> Result<()> {
        if self.account.converts_pictures != Some(false) {
            return Ok(());
        }
        let id = self.next_id("own-vcard");
        self.account
            .iqs
            .insert(id.clone(), AccountIq::OwnVCard(photo));
        let iq = tokio_xmpp::parsers::iq::Iq::Get {
            from: None,
            to: None,
            id,
            payload: Element::builder("vCard", ns::VCARD).build(),
        };
        self.send(iq.into()).await
    }

    pub(crate) async fn on_own_vcard(
        &mut self,
        photo: Photo,
        result: Result<Option<Element>, StanzaError>,
    ) -> Result<()> {
        let empty = || Element::builder("vCard", ns::VCARD).build();
        let vcard = match result {
            Ok(vcard) => vcard
                .filter(|vcard| vcard.is("vCard", ns::VCARD))
                .unwrap_or_else(empty),
            Err(e) if e.defined_condition == DefinedCondition::ItemNotFound => empty(),
            // Writing one now could lose what is in it.
            Err(e) => {
                log::info!("the user's vCard: {}", reason(&e));
                return Ok(());
            }
        };
        let current = vcard_photo(&vcard).map(|bytes| sha1_hex(&bytes));
        let png = match photo {
            Photo::Set(png) => png,
            Photo::Fill if current.is_some() => return self.photo_in_vcard(current).await,
            Photo::Fill => self
                .avatars
                .known
                .get(&self.own)
                .filter(|known| known.source == Source::Pep)
                .and_then(|known| self.kept_avatar(&known.hash)),
        };
        let hash = png.as_deref().map(sha1_hex);
        if hash == current {
            return self.photo_in_vcard(hash).await;
        }
        let vcard = with_photo(vcard, png.as_deref());
        self.send_account_iq(None, vcard, AccountIq::OwnVCardSet(hash))
            .await
    }

    /// The vCard has this picture now: tell everyone who gets the user's
    /// presence, if they were told something else.
    pub(crate) async fn photo_in_vcard(&mut self, hash: Option<String>) -> Result<()> {
        if self.avatars.in_vcard.as_ref() == Some(&hash) {
            return Ok(());
        }
        if let Some(path) = self.vcard_photo_path()
            && let Err(e) = caelum_core::fs::write(path, hash.as_deref().unwrap_or_default())
        {
            log::warn!("keeping the hash of the vCard's picture: {e}");
        }
        self.avatars.in_vcard = Some(hash);
        self.send_own_presence().await
    }

    /// Another client of the user names a picture in its presence: if not
    /// the one named here, one of them is out of date (XEP-0153 §4.3).
    pub(crate) async fn own_photo_named(&mut self, presence: &Presence) -> Result<()> {
        let Some(named) = presence
            .payloads
            .iter()
            .find(|p| p.is("x", ns::VCARD_UPDATE))
            .and_then(|x| VCardUpdate::try_from(x.clone()).ok())
            .and_then(|update| update.photo)
        else {
            return Ok(());
        };
        let named = named
            .data
            .map(|hash| hash.iter().map(|b| format!("{b:02x}")).collect::<String>());
        match &self.avatars.in_vcard {
            Some(known) if *known != named => self.change_vcard_photo(Photo::Fill).await,
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_picture_leaves_the_rest_of_the_vcard() {
        let vcard: Element = "<vCard xmlns='vcard-temp'><FN>Ann</FN>\
             <PHOTO><TYPE>image/gif</TYPE><BINVAL>b2xk</BINVAL></PHOTO>\
             <TEL><HOME/><NUMBER>1</NUMBER></TEL></vCard>"
            .parse()
            .unwrap();
        let changed = with_photo(vcard, Some(b"new"));
        assert_eq!(vcard_photo(&changed).as_deref(), Some(&b"new"[..]));
        let without = with_photo(changed, None);
        assert_eq!(vcard_photo(&without), None);
        let names: Vec<_> = without.children().map(|c| c.name()).collect();
        assert_eq!(names, ["FN", "TEL"]);
    }

    #[test]
    fn presence_names_the_picture_or_says_there_is_none() {
        let hash = sha1_hex(b"new");
        let read = |x| VCardUpdate::try_from(x).unwrap().photo.unwrap().data;
        assert_eq!(
            read(update(Some(&hash))).map(|h| h[..2].to_vec()),
            Some(vec![0xc2, 0xa6])
        );
        assert_eq!(read(update(None)), None);
    }
}
