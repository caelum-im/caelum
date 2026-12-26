// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! The account itself: its password and closing it (In-Band
//! Registration, XEP-0077), and the pictures the user publishes, their
//! own (User Avatar, XEP-0084) and a room's (XEP-0486, through the room's
//! vCard).

use std::collections::HashMap;
use std::path::PathBuf;

use anyhow::{Context as _, Result, anyhow, bail};
use base64::Engine as _;
use caelum_core::{AccountEvent, BackendEvent, ConversationId, secret_keys};
use sha1::{Digest as _, Sha1};
use tokio_xmpp::jid::{BareJid, Jid};
use tokio_xmpp::minidom::Element;
use tokio_xmpp::minidom::rxml::xml_ncname;
use tokio_xmpp::parsers::disco::{DiscoInfoQuery, DiscoInfoResult};
use tokio_xmpp::parsers::iq::Iq;
use tokio_xmpp::parsers::ns;
use tokio_xmpp::parsers::stanza_error::{DefinedCondition, StanzaError};

use crate::own_vcard::Photo;
use crate::{Session, reason};

/// The side of a published picture, in pixels. Small, as every contact
/// downloads it and some servers limit PEP items.
const AVATAR_SIZE: u32 = 256;
const NS_VCARD: &str = "vcard-temp";
/// The server keeps a vCard's picture and the published one the same
/// (XEP-0398).
const NS_PICTURE_CONVERSION: &str = "urn:xmpp:pep-vcard-conversion:0";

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
    /// The user's name for their contacts, or none.
    Nickname(Option<String>),
    /// The name a contact chose.
    NicknameOf(BareJid),
    /// What the account can do on its server.
    Features,
    /// The user's vCard, whose picture is to change.
    OwnVCard(Photo),
    /// The user's vCard with its new picture, by hash.
    OwnVCardSet(Option<String>),
    /// A room's vCard with its new picture.
    RoomVCard(BareJid),
}

#[derive(Default)]
pub struct AccountSession {
    pub iqs: HashMap<String, AccountIq>,
    /// The server closed the account: the session ends.
    pub removed: bool,
    /// Whether the server gives clients that know only vCards the user's
    /// picture (XEP-0398); `None` until it answered.
    pub converts_pictures: Option<bool>,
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
        caelum_core::fs::read(path).with_context(|| format!("cannot read {}", path.display()))?;
    caelum_image::avatar_png(&bytes, AVATAR_SIZE).await
}

impl Session {
    pub(crate) async fn send_account_iq(
        &mut self,
        to: Option<Jid>,
        payload: Element,
        kind: AccountIq,
    ) -> Result<()> {
        let id = self.next_id("account");
        self.account.iqs.insert(id.clone(), kind);
        self.send(crate::iq_set(id, to, payload).into()).await
    }

    /// Asks what the server does for the account by itself.
    pub(crate) async fn ask_account_features(&mut self) -> Result<()> {
        let id = self.next_id("account-features");
        self.account.iqs.insert(id.clone(), AccountIq::Features);
        let own = Jid::from(self.own.clone());
        self.send(
            Iq::from_get(id, DiscoInfoQuery { node: None })
                .with_to(own)
                .into(),
        )
        .await
    }

    /// Whether `password` is the account's, so that someone at an
    /// unlocked device cannot take the account over.
    fn check_password(&self, password: &str) -> bool {
        password == self.password
    }

    /// Changes the password on the server (XEP-0077 §3.3).
    pub(crate) async fn change_password(&mut self, current: &str, new: &str) -> Result<()> {
        if !self.check_password(current) {
            self.ctx.events.send(AccountEvent::PasswordChanged(Err(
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
            self.ctx.events.send(AccountEvent::DeleteFailed(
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
                self.keep_avatar(&hash, &png);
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
                self.ctx.events.send(AccountEvent::PasswordChanged(Ok(())));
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
                    .send(AccountEvent::PasswordChanged(Err(message)));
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
                self.ctx.events.send(AccountEvent::DeleteFailed(message));
            }
            (AccountIq::Nickname(name), Ok(_)) => self.chose_name(self.own.clone(), name),
            (AccountIq::Nickname(_), Err(error)) => {
                let reason = reason(&error);
                self.ctx
                    .events
                    .error(format!("Your server did not change your name: {reason}"));
            }
            (AccountIq::NicknameOf(contact), Ok(payload)) => {
                self.on_name_of(contact, payload.as_ref());
            }
            // They have not chosen one, or do not say.
            (AccountIq::NicknameOf(_), Err(_)) => {}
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
            (AccountIq::AvatarMetadata { metadata, .. }, Ok(_)) => {
                let hash = metadata
                    .get_child("info", ns::AVATAR_METADATA)
                    .and_then(|info| info.attr("id"));
                match hash.map(|hash| self.kept_avatar(hash)) {
                    Some(None) => log::warn!("the published picture was not kept"),
                    Some(png) => self.change_vcard_photo(Photo::Set(png)).await?,
                    None => self.change_vcard_photo(Photo::Set(None)).await?,
                }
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
            (AccountIq::Features, result) => {
                // A server that does not say does not convert.
                let features = result
                    .ok()
                    .flatten()
                    .and_then(|info| DiscoInfoResult::try_from(info).ok())
                    .map(|info| info.features)
                    .unwrap_or_default();
                self.account.converts_pictures = Some(features.contains(NS_PICTURE_CONVERSION));
                self.vcard_stream_started().await?;
                self.muc.converts_bookmarks = Some(crate::legacy_bookmarks::converted(&features));
                self.write_all_legacy_bookmarks().await?;
            }
            (AccountIq::OwnVCard(photo), result) => self.on_own_vcard(photo, result).await?,
            (AccountIq::OwnVCardSet(hash), Ok(_)) => self.photo_in_vcard(hash).await?,
            // Clients that know the published one still show it.
            (AccountIq::OwnVCardSet(_), Err(error)) => {
                log::warn!("the picture in the user's vCard: {}", reason(&error));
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

/// The data forms namespace (XEP-0004).
const NS_DATA: &str = "jabber:x:data";
/// Out-of-band data (XEP-0066): where a server sends people to register.
const NS_OOB: &str = "jabber:x:oob";

/// Creates the account on its server, before signing in to it (XEP-0077
/// §3.1): on a stream of its own, as registration comes before
/// authentication.
pub(crate) async fn register(own: &BareJid, server: &str, password: &str) -> Result<()> {
    use futures_util::{SinkExt, StreamExt as _};
    use tokio_xmpp::parsers::iq::Iq;
    use tokio_xmpp::xmlstream::XmppStreamElement;
    use tokio_xmpp::xmlstream::{ReadError, Timeouts};
    use tokio_xmpp::{Stanza, connect::ServerConnector};

    let name = own.node().context("enter a JID like you@example.org")?;
    crate::set_tls_config();
    // The connector waits forever once no one hears its attempts.
    let (connector, _attempts) = crate::connector::ReportingConnector::new(server)?;
    let (pending, _) = ServerConnector::connect(
        &connector,
        &Jid::from(own.clone()),
        ns::JABBER_CLIENT,
        Timeouts::tight(),
    )
    .await
    .with_context(|| format!("cannot reach {}", own.domain()))?;
    let (_, mut stream) = pending
        .recv_features::<XmppStreamElement>()
        .await
        .with_context(|| format!("{} did not start the connection", own.domain()))?;

    let mut exchange = async |id: &str, iq: Iq| -> Result<Result<Option<Element>, StanzaError>> {
        stream
            .send(&XmppStreamElement::Stanza(Stanza::Iq(iq)))
            .await
            .context("the connection failed")?;
        loop {
            match stream.next().await {
                Some(Ok(XmppStreamElement::Stanza(Stanza::Iq(answer)))) => match answer {
                    Iq::Result {
                        id: answer,
                        payload,
                        ..
                    } if answer == id => return Ok(Ok(payload)),
                    Iq::Error {
                        id: answer, error, ..
                    } if answer == id => return Ok(Err(error)),
                    _ => {}
                },
                Some(Ok(XmppStreamElement::StreamError(error))) => {
                    bail!("the server ended the connection: {error}")
                }
                Some(Ok(_)) | Some(Err(ReadError::SoftTimeout | ReadError::ParseError(_))) => {}
                Some(Err(e)) => bail!("the connection failed: {e}"),
                None => bail!("the server ended the connection"),
            }
        }
    };

    let fields = match exchange(
        "register-fields",
        crate::iq_get("register-fields".into(), None, register_query(vec![])),
    )
    .await?
    {
        Ok(Some(query)) => query,
        Ok(None) | Err(_) => bail!(
            "{} does not let apps create accounts. Create one on its website, then sign in.",
            own.domain()
        ),
    };
    let request = registration_request(own, name.as_str(), password, &fields)?;
    let answer = exchange("register", crate::iq_set("register".into(), None, request)).await?;
    let _ = SinkExt::<&XmppStreamElement>::close(&mut stream).await;
    answer
        .map(drop)
        .map_err(|e| anyhow!(registration_refused(own, &e)))
}

/// The request that registers `name` with `password`, if the server asks
/// for nothing more than these; or why Vireo cannot register there.
fn registration_request(
    own: &BareJid,
    name: &str,
    password: &str,
    fields: &Element,
) -> Result<Element> {
    let elsewhere = || {
        let website = fields
            .get_child("x", NS_OOB)
            .and_then(|x| x.get_child("url", NS_OOB))
            .map(|url| url.text())
            .filter(|url| !url.trim().is_empty());
        match website {
            Some(url) => format!(
                "{} asks for more than a name and a password. Create the account at {}, then sign in.",
                own.domain(),
                url.trim()
            ),
            None => format!(
                "{} asks for more than a name and a password. Create the account on its website, then sign in.",
                own.domain()
            ),
        }
    };
    if fields.has_child("registered", ns::REGISTER) {
        bail!("{own} already exists. Sign in instead.");
    }
    if let Some(form) = fields.get_child("x", NS_DATA) {
        // A form is what the server wants filled (XEP-0077 §6): its hidden
        // fields go back as they came.
        let mut submit = Element::builder("x", NS_DATA).attr(xml_ncname!("type").into(), "submit");
        for field in form.children().filter(|c| c.is("field", NS_DATA)) {
            let var = field.attr("var").unwrap_or_default();
            let value = match (var, field.attr("type")) {
                ("username", _) => name.to_owned(),
                ("password", _) => password.to_owned(),
                (_, Some("hidden")) => field
                    .get_child("value", NS_DATA)
                    .map(Element::text)
                    .unwrap_or_default(),
                (_, Some("fixed")) => continue,
                _ if field.has_child("required", NS_DATA) => bail!(elsewhere()),
                _ => continue,
            };
            submit = submit.append(
                Element::builder("field", NS_DATA)
                    .attr(xml_ncname!("var").into(), var)
                    .append(text_element("value", NS_DATA, &value))
                    .build(),
            );
        }
        return Ok(register_query(vec![submit.build()]));
    }
    // Every field a server lists is one it wants (XEP-0077 §3.1).
    let wanted = fields
        .children()
        .filter(|c| c.ns() == ns::REGISTER)
        .any(|c| !matches!(c.name(), "instructions" | "username" | "password"));
    if wanted {
        bail!(elsewhere());
    }
    Ok(register_query(vec![
        text_element("username", ns::REGISTER, name),
        text_element("password", ns::REGISTER, password),
    ]))
}

/// Why the server did not create the account, for the user.
fn registration_refused(own: &BareJid, error: &StanzaError) -> String {
    let said = error
        .texts
        .values()
        .next()
        .map(|t| format!(" ({t})"))
        .unwrap_or_default();
    match error.defined_condition {
        DefinedCondition::Conflict => format!("{own} is taken. Choose another name."),
        DefinedCondition::NotAcceptable | DefinedCondition::BadRequest => {
            format!(
                "{} did not accept this name or password{said}.",
                own.domain()
            )
        }
        DefinedCondition::ResourceConstraint | DefinedCondition::PolicyViolation => format!(
            "{} is not taking new accounts from here right now{said}. Try again later.",
            own.domain()
        ),
        _ => format!(
            "{} does not let apps create accounts{said}. Create one on its website, then sign in.",
            own.domain()
        ),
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
        assert!(request.contains(&format!("id='{hash}'")), "{request}");
    }

    #[test]
    fn a_room_vcard_holds_only_the_picture() {
        let vcard = room_vcard(Some(b"x"));
        let photo = vcard.get_child("PHOTO", NS_VCARD).unwrap();
        assert_eq!(photo.get_child("BINVAL", NS_VCARD).unwrap().text(), "eA==");
        assert!(room_vcard(None).children().next().is_none());
    }

    fn own() -> BareJid {
        BareJid::new("alice@example.org").unwrap()
    }

    #[test]
    fn plain_fields_get_a_name_and_a_password() {
        let fields: Element = "<query xmlns='jabber:iq:register'><instructions>Choose</instructions><username/><password/></query>".parse().unwrap();
        let request = registration_request(&own(), "alice", "secret", &fields).unwrap();
        assert_eq!(
            request.get_child("username", ns::REGISTER).unwrap().text(),
            "alice"
        );
        assert_eq!(
            request.get_child("password", ns::REGISTER).unwrap().text(),
            "secret"
        );
    }

    #[test]
    fn other_fields_send_people_to_the_website() {
        let fields: Element = "<query xmlns='jabber:iq:register'><username/><password/><email/><x xmlns='jabber:x:oob'><url>https://example.org/join</url></x></query>".parse().unwrap();
        let refusal = registration_request(&own(), "alice", "secret", &fields).unwrap_err();
        assert!(
            refusal.to_string().contains("https://example.org/join"),
            "{refusal}"
        );
    }

    #[test]
    fn a_form_is_filled_and_its_hidden_fields_returned() {
        let fields: Element =
            "<query xmlns='jabber:iq:register'><x xmlns='jabber:x:data' type='form'>\
            <field var='FORM_TYPE' type='hidden'><value>jabber:iq:register</value></field>\
            <field var='note' type='fixed'><value>Hello</value></field>\
            <field var='username' type='text-single'><required/></field>\
            <field var='password' type='text-private'><required/></field>\
            <field var='nickname' type='text-single'/>\
            </x></query>"
                .parse()
                .unwrap();
        let request = registration_request(&own(), "alice", "secret", &fields).unwrap();
        let form = request.get_child("x", NS_DATA).unwrap();
        assert_eq!(form.attr("type"), Some("submit"));
        let values: Vec<_> = form
            .children()
            .map(|f| {
                (
                    f.attr("var").unwrap().to_owned(),
                    f.get_child("value", NS_DATA).unwrap().text(),
                )
            })
            .collect();
        assert_eq!(
            values,
            [
                ("FORM_TYPE".to_owned(), "jabber:iq:register".to_owned()),
                ("username".to_owned(), "alice".to_owned()),
                ("password".to_owned(), "secret".to_owned()),
            ]
        );
    }

    #[test]
    fn a_captcha_is_refused() {
        let fields: Element =
            "<query xmlns='jabber:iq:register'><x xmlns='jabber:x:data' type='form'>\
            <field var='username'><required/></field><field var='password'><required/></field>\
            <field var='ocr' type='text-single'><required/></field>\
            </x></query>"
                .parse()
                .unwrap();
        assert!(registration_request(&own(), "alice", "secret", &fields).is_err());
    }

    #[test]
    fn a_taken_name_is_reported() {
        let error = StanzaError::new(
            tokio_xmpp::parsers::stanza_error::ErrorType::Cancel,
            DefinedCondition::Conflict,
            "en",
            "",
        );
        assert!(registration_refused(&own(), &error).contains("taken"));
    }
}
