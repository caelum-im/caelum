//! The account itself: its password and closing it (In-Band
//! Registration, XEP-0077), and the pictures the user publishes, their
//! own (User Avatar, XEP-0084) and a room's (XEP-0486, through the room's
//! vCard).

use std::collections::HashMap;
use std::path::PathBuf;

use anemo_core::{BackendEvent, ConversationId, secret_keys};
use anyhow::{Context as _, Result, bail};
use base64::Engine as _;
use sha1::{Digest as _, Sha1};
use tokio_xmpp::jid::{BareJid, Jid};
use tokio_xmpp::minidom::Element;
use tokio_xmpp::minidom::rxml::xml_ncname;
use tokio_xmpp::parsers::ns;
use tokio_xmpp::parsers::stanza_error::{DefinedCondition, StanzaError};

use crate::Session;

/// The side of a published picture, in pixels. Small, as every contact
/// downloads it and some servers limit PEP items.
const AVATAR_SIZE: u32 = 256;
const NS_VCARD: &str = "vcard-temp";

pub enum AccountIq {
    /// A new password, which the server takes once this answers.
    Password(String),
    /// Closing the account (XEP-0077 §3.2).
    Remove,
    /// The picture's data, published before its metadata (XEP-0084 §4).
    AvatarData {
        metadata: Element,
        data: Element,
        with_options: bool,
    },
    /// The metadata that makes the published picture the user's, or with
    /// no info, says there is none.
    AvatarMetadata {
        metadata: Element,
        with_options: bool,
    },
    /// A room's vCard with its new picture.
    RoomVCard(BareJid),
}

#[derive(Default)]
pub struct AccountSession {
    pub iqs: HashMap<String, AccountIq>,
    /// The server closed the account: the session ends.
    pub removed: bool,
}

impl AccountSession {
    /// The server was asked to close the account and has not answered.
    pub fn removing(&self) -> bool {
        self.iqs
            .values()
            .any(|kind| matches!(kind, AccountIq::Remove))
    }
}

/// A `jabber:iq:register` query, for the server the account is on.
fn register_query(children: Vec<Element>) -> Element {
    Element::builder("query", ns::REGISTER)
        .append_all(children)
        .build()
}

fn text_element(name: &str, namespace: &str, text: &str) -> Element {
    Element::builder(name, namespace).append(text).build()
}

/// A PEP publish to `node`; with options, readable by anyone, so people in
/// rooms who did not add the user see the picture too.
pub fn publish(node: &str, item_id: Option<&str>, item: Element, with_options: bool) -> Element {
    let mut entry = Element::builder("item", ns::PUBSUB);
    if let Some(id) = item_id {
        entry = entry.attr(xml_ncname!("id").into(), id);
    }
    let mut pubsub = Element::builder("pubsub", ns::PUBSUB).append(
        Element::builder("publish", ns::PUBSUB)
            .attr(xml_ncname!("node").into(), node)
            .append(entry.append(item).build())
            .build(),
    );
    if with_options {
        let field = |var: &str, value: &str| {
            Element::builder("field", ns::DATA_FORMS)
                .attr(xml_ncname!("var").into(), var)
                .append(text_element("value", ns::DATA_FORMS, value))
                .build()
        };
        let form_type = Element::builder("field", ns::DATA_FORMS)
            .attr(xml_ncname!("var").into(), "FORM_TYPE")
            .attr(xml_ncname!("type").into(), "hidden")
            .append(text_element(
                "value",
                ns::DATA_FORMS,
                "http://jabber.org/protocol/pubsub#publish-options",
            ))
            .build();
        pubsub = pubsub.append(
            Element::builder("publish-options", ns::PUBSUB)
                .append(
                    Element::builder("x", ns::DATA_FORMS)
                        .attr(xml_ncname!("type").into(), "submit")
                        .append(form_type)
                        .append(field("pubsub#access_model", "open"))
                        .build(),
                )
                .build(),
        );
    }
    pubsub.build()
}

/// The data and metadata items of a PNG picture, and its hash.
pub fn avatar_items(png: &[u8], size: u32) -> (String, Element, Element) {
    let hash: String = Sha1::digest(png)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let data = text_element(
        "data",
        ns::AVATAR_DATA,
        &base64::engine::general_purpose::STANDARD.encode(png),
    );
    let info = Element::builder("info", ns::AVATAR_METADATA)
        .attr(xml_ncname!("bytes").into(), png.len().to_string())
        .attr(xml_ncname!("id").into(), hash.as_str())
        .attr(xml_ncname!("type").into(), "image/png")
        .attr(xml_ncname!("width").into(), size.to_string())
        .attr(xml_ncname!("height").into(), size.to_string())
        .build();
    let metadata = Element::builder("metadata", ns::AVATAR_METADATA)
        .append(info)
        .build();
    (hash, data, metadata)
}

/// A room's vCard holding only its picture, or nothing.
pub fn room_vcard(png: Option<&[u8]>) -> Element {
    let mut vcard = Element::builder("vCard", NS_VCARD);
    if let Some(png) = png {
        vcard = vcard.append(
            Element::builder("PHOTO", NS_VCARD)
                .append(text_element("TYPE", NS_VCARD, "image/png"))
                .append(text_element(
                    "BINVAL",
                    NS_VCARD,
                    &base64::engine::general_purpose::STANDARD.encode(png),
                ))
                .build(),
        );
    }
    vcard.build()
}

/// What an error says, for the user.
fn reason(error: &StanzaError) -> String {
    error
        .texts
        .values()
        .next()
        .cloned()
        .unwrap_or_else(|| format!("{:?}", error.defined_condition))
}

/// Whether a refused publish may work without publish options, which
/// some servers do not take (XEP-0060 §7.1.5).
fn options_refused(error: &StanzaError) -> bool {
    matches!(
        error.defined_condition,
        DefinedCondition::Conflict
            | DefinedCondition::BadRequest
            | DefinedCondition::FeatureNotImplemented
            | DefinedCondition::NotAcceptable
            | DefinedCondition::PolicyViolation
            | DefinedCondition::ResourceConstraint
    ) || error.other.is_some()
}

/// A picture file made into a square PNG.
async fn avatar_png(path: &PathBuf) -> Result<Vec<u8>> {
    let bytes =
        anemo_core::fs::read(path).with_context(|| format!("cannot read {}", path.display()))?;
    anemo_image::avatar_png(&bytes, AVATAR_SIZE).await
}

impl Session {
    async fn send_account_iq(
        &mut self,
        to: Option<Jid>,
        payload: Element,
        kind: AccountIq,
    ) -> Result<()> {
        let id = self.next_id("account");
        self.account.iqs.insert(id.clone(), kind);
        self.send(crate::iq_set(id, to, payload).into()).await
    }

    /// Whether `password` is the account's, so that someone at an
    /// unlocked device cannot take the account over.
    fn check_password(&self, password: &str) -> bool {
        password == self.password
    }

    /// Changes the password on the server (XEP-0077 §3.3).
    pub(crate) async fn change_password(&mut self, current: &str, new: &str) -> Result<()> {
        if !self.check_password(current) {
            self.ctx.events.send(BackendEvent::PasswordChanged(Err(
                "That is not your current password.".into(),
            )));
            return Ok(());
        }
        if new.is_empty() {
            bail!("enter a new password");
        }
        let user = self.own.node().map(|n| n.to_string()).unwrap_or_default();
        let query = register_query(vec![
            text_element("username", ns::REGISTER, &user),
            text_element("password", ns::REGISTER, new),
        ]);
        let server = Jid::from(BareJid::from_parts(None, self.own.domain()));
        self.send_account_iq(Some(server), query, AccountIq::Password(new.to_owned()))
            .await
    }

    /// Closes the account on the server for good (XEP-0077 §3.2).
    pub(crate) async fn delete_account(&mut self, password: &str) -> Result<()> {
        if !self.check_password(password) {
            self.ctx.events.send(BackendEvent::DeleteFailed(
                "That is not your password.".into(),
            ));
            return Ok(());
        }
        let query = register_query(vec![Element::builder("remove", ns::REGISTER).build()]);
        let server = Jid::from(BareJid::from_parts(None, self.own.domain()));
        self.send_account_iq(Some(server), query, AccountIq::Remove)
            .await
    }

    /// Publishes the user's picture, or says there is none (XEP-0084).
    pub(crate) async fn set_own_avatar(&mut self, path: Option<PathBuf>) -> Result<()> {
        match path {
            Some(path) => {
                let png = avatar_png(&path).await?;
                let (hash, data, metadata) = avatar_items(&png, AVATAR_SIZE);
                let request = publish(ns::AVATAR_DATA, Some(&hash), data.clone(), true);
                self.send_account_iq(
                    None,
                    request,
                    AccountIq::AvatarData {
                        metadata,
                        data,
                        with_options: true,
                    },
                )
                .await
            }
            None => {
                let metadata = Element::builder("metadata", ns::AVATAR_METADATA).build();
                self.publish_avatar_metadata(metadata, true).await
            }
        }
    }

    async fn publish_avatar_metadata(
        &mut self,
        metadata: Element,
        with_options: bool,
    ) -> Result<()> {
        let id = metadata
            .get_child("info", ns::AVATAR_METADATA)
            .and_then(|info| info.attr("id"))
            .map(str::to_owned);
        let request = publish(
            ns::AVATAR_METADATA,
            id.as_deref(),
            metadata.clone(),
            with_options,
        );
        self.send_account_iq(
            None,
            request,
            AccountIq::AvatarMetadata {
                metadata,
                with_options,
            },
        )
        .await
    }

    /// Sets a room's picture through its vCard, as owners may (XEP-0486
    /// §4); the room then tells its occupants the new hash.
    pub(crate) async fn publish_room_avatar(
        &mut self,
        conversation: &ConversationId,
        path: Option<PathBuf>,
    ) -> Result<()> {
        let room = BareJid::new(&conversation.0)?;
        self.require_room(&room)?;
        let png = match path {
            Some(path) => Some(avatar_png(&path).await?),
            None => None,
        };
        let vcard = room_vcard(png.as_deref());
        self.send_account_iq(
            Some(Jid::from(room.clone())),
            vcard,
            AccountIq::RoomVCard(room),
        )
        .await
    }

    pub(crate) async fn on_account_iq(
        &mut self,
        kind: AccountIq,
        result: Result<Option<Element>, StanzaError>,
    ) -> Result<()> {
        match (kind, result) {
            (AccountIq::Password(new), Ok(_)) => {
                self.ctx
                    .storage
                    .set_secret(&self.ctx.account, secret_keys::XMPP_PASSWORD, &new)?;
                self.password = new;
                self.reconnect_with_password()?;
                self.ctx.events.send(BackendEvent::PasswordChanged(Ok(())));
            }
            (AccountIq::Password(_), Err(error)) => {
                let message = match error.defined_condition {
                    DefinedCondition::NotAuthorized | DefinedCondition::NotAllowed => {
                        "Your server does not let you change the password here; change it on \
                         its website."
                            .to_owned()
                    }
                    _ => format!(
                        "Your server did not change the password: {}",
                        reason(&error)
                    ),
                };
                self.ctx
                    .events
                    .send(BackendEvent::PasswordChanged(Err(message)));
            }
            (AccountIq::Remove, Ok(_)) => self.account.removed = true,
            (AccountIq::Remove, Err(error)) => {
                let message = match error.defined_condition {
                    DefinedCondition::NotAllowed | DefinedCondition::Forbidden => {
                        "Your server does not let you close the account here; ask its \
                         administrators."
                            .to_owned()
                    }
                    _ => format!("Your server did not close the account: {}", reason(&error)),
                };
                self.ctx.events.send(BackendEvent::DeleteFailed(message));
            }
            (AccountIq::AvatarData { metadata, .. }, Ok(_)) => {
                self.publish_avatar_metadata(metadata, true).await?;
            }
            (
                AccountIq::AvatarData {
                    metadata,
                    data,
                    with_options: true,
                },
                Err(error),
            ) if options_refused(&error) => {
                let hash = metadata
                    .get_child("info", ns::AVATAR_METADATA)
                    .and_then(|info| info.attr("id"))
                    .map(str::to_owned);
                let request = publish(ns::AVATAR_DATA, hash.as_deref(), data.clone(), false);
                self.send_account_iq(
                    None,
                    request,
                    AccountIq::AvatarData {
                        metadata,
                        data,
                        with_options: false,
                    },
                )
                .await?;
            }
            (AccountIq::AvatarMetadata { .. }, Ok(_)) => {
                // The server's notification shows the picture.
                self.ctx
                    .events
                    .send(BackendEvent::Done("Picture updated".into()));
            }
            (
                AccountIq::AvatarMetadata {
                    metadata,
                    with_options: true,
                },
                Err(error),
            ) if options_refused(&error) => {
                self.publish_avatar_metadata(metadata, false).await?;
            }
            (AccountIq::AvatarData { .. } | AccountIq::AvatarMetadata { .. }, Err(error)) => {
                self.ctx.events.error(format!(
                    "Your server did not take the picture: {}",
                    reason(&error)
                ));
            }
            (AccountIq::RoomVCard(room), Ok(_)) => {
                // Rooms announce the change with status 104, but not all.
                self.request_room_info(&room).await?;
                self.ctx
                    .events
                    .send(BackendEvent::Done("Room picture updated".into()));
            }
            (AccountIq::RoomVCard(_), Err(error)) => {
                self.ctx.events.error(format!(
                    "The room did not take the picture: {}",
                    reason(&error)
                ));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_is_published_by_its_hash() {
        let (hash, data, metadata) = avatar_items(b"png bytes", 256);
        assert_eq!(hash.len(), 40);
        let info = metadata.get_child("info", ns::AVATAR_METADATA).unwrap();
        assert_eq!(info.attr("id"), Some(hash.as_str()));
        assert_eq!(info.attr("bytes"), Some("9"));
        assert_eq!(info.attr("type"), Some("image/png"));
        assert_eq!(data.text(), "cG5nIGJ5dGVz");
        let request = String::from(&publish(ns::AVATAR_DATA, Some(&hash), data, true));
        assert!(request.contains("pubsub#access_model"));
        assert!(request.contains(&format!("id=\"{hash}\"")));
    }

    #[test]
    fn a_room_vcard_holds_only_the_picture() {
        let vcard = room_vcard(Some(b"x"));
        let photo = vcard.get_child("PHOTO", NS_VCARD).unwrap();
        assert_eq!(photo.get_child("BINVAL", NS_VCARD).unwrap().text(), "eA==");
        assert!(room_vcard(None).children().next().is_none());
    }
}
