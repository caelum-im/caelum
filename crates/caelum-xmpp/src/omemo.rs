// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! OMEMO for one session, in both versions: legacy OMEMO (XEP-0384
//! version 0.3, as Conversations, Dino, Gajim and Monal speak it) and
//! OMEMO 2 (`urn:xmpp:omemo:2`, with its content in a Stanza Content
//! Encryption envelope, XEP-0420). Device lists and bundles over PEP,
//! encrypting messages to contacts and to private rooms (XEP-0384 §5.6),
//! and decrypting incoming ones. Each device is encrypted for in the
//! newest version it supports, so one message can carry an element of
//! each version.
//!
//! Sending may have to wait for a contact's device list and bundles, so an
//! encrypted message is queued until its key fetches finish or time out.

use std::collections::HashSet;
use std::time::Duration;

use web_time::Instant;

use anyhow::{Result, anyhow};
use caelum_core::{
    BackendContext, ConversationId, ConversationSecurity, DeviceKey, EncryptionEvent, KeyTrust,
    MessageState, RoomEvent, secret_keys,
};
use caelum_omemo::{Omemo, Trust, Version, cache_key, xml as oxml};
use tokio_xmpp::jid::{BareJid, Jid};
use tokio_xmpp::minidom::Element;
use tokio_xmpp::minidom::rxml::xml_ncname;
use tokio_xmpp::parsers::iq::Iq;
use tokio_xmpp::parsers::message::{Lang, Message as XmppMessage, Thread};
use tokio_xmpp::parsers::ns;
use tokio_xmpp::parsers::stanza_error::{DefinedCondition, StanzaError};

use crate::{Session, hint};

/// Advertised so the server pushes device list changes (XEP-0163).
pub const DEVICE_LIST_NOTIFY: &str = "eu.siacs.conversations.axolotl.devicelist+notify";
/// The same for OMEMO 2 device lists.
pub const DEVICE_LIST_NOTIFY_2: &str = "urn:xmpp:omemo:2:devices+notify";
/// Stanza Content Encryption (XEP-0420), which OMEMO 2 encrypts.
const NS_SCE: &str = "urn:xmpp:sce:1";
/// Namespaces of elements the server acts on, which stay outside an SCE
/// envelope and are ignored inside one (XEP-0420 §5).
const SERVER_NAMESPACES: [&str; 4] = [
    "urn:xmpp:hints",
    "urn:xmpp:sid:0",
    "urn:xmpp:eme:0",
    "http://jabber.org/protocol/address",
];
/// Elements about a message's content that OMEMO 2 encrypts with it:
/// corrections (XEP-0308), replies (XEP-0461) and their fallback marker
/// (XEP-0428), what hides the text (XEP-0382), whom it mentions
/// (XEP-0513, XEP-0372) and the file it shares (XEP-0447).
const CONTENT_NAMESPACES: [&str; 9] = [
    "urn:xmpp:message-correct:0",
    "urn:xmpp:reply:0",
    "urn:xmpp:fallback:0",
    crate::spoiler::NS_SPOILER,
    crate::mention::NS_MARKUP,
    crate::mention::NS_REFERENCE,
    crate::sharing::NS_SHARING,
    crate::sharing::NS_ATTACHING,
    crate::stickers::NS_STICKERS,
];
/// How long an encrypted message waits for device lists and bundles.
const KEY_WAIT: Duration = Duration::from_secs(15);

/// An OMEMO-related IQ in flight.
pub enum OmemoIq {
    /// A device list fetch, with the number of pushed lists of that JID
    /// and version seen when it was sent.
    DeviceList(BareJid, Version, u64),
    Bundle(BareJid, Version, u32),
    Publish {
        node: String,
        item_id: String,
        item: Element,
        with_options: bool,
    },
}

impl OmemoIq {
    fn describe(&self) -> String {
        match self {
            OmemoIq::DeviceList(jid, version, _) => format!("{version:?} device list of {jid}"),
            OmemoIq::Bundle(jid, version, device) => {
                format!("{version:?} bundle of {jid}/{device}")
            }
            OmemoIq::Publish { node, .. } => format!("publish {node}"),
        }
    }

    fn waits_for(&self, jid: &BareJid) -> bool {
        matches!(self, OmemoIq::DeviceList(j, ..) | OmemoIq::Bundle(j, ..) if j == jid)
    }
}

/// A message to encrypt once its recipients' keys are known.
pub struct QueuedSend {
    pub to: BareJid,
    pub id: String,
    /// The stanza without body. Elements about its content (corrections,
    /// replies) are copied into an OMEMO 2 envelope, and stay outside only
    /// for legacy OMEMO recipients.
    pub stanza: XmppMessage,
    pub body: String,
    pub deadline: Instant,
    /// Goes right after it, if it goes.
    pub then: Option<Box<QueuedSend>>,
}

/// What became of an incoming message's encryption.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Incoming {
    /// Not encrypted.
    Plain,
    /// Decrypted; the body is in the stanza.
    Decrypted,
    /// Not readable; the stanza's body says why.
    Failed,
    /// Nothing to show: a message that only carries keys.
    KeysOnly,
}

/// Per-session OMEMO bookkeeping.
#[derive(Default)]
pub struct OmemoSession {
    pub omemo: Option<Omemo>,
    pub iqs: std::collections::HashMap<String, OmemoIq>,
    pub queue: Vec<QueuedSend>,
    /// Device lists fetched since the stream started.
    fetched_lists: HashSet<(BareJid, Version)>,
    /// How many device lists of each JID and version arrived by push, so a
    /// fetch answered after a newer push does not overwrite it.
    pushed_lists: std::collections::HashMap<(BareJid, Version), u64>,
    /// Bundles fetched since the stream started, so a missing one is not
    /// asked for with every message.
    fetched_bundles: HashSet<(BareJid, Version, u32)>,
    /// Who was asked once more for an OMEMO 2 device list since the stream
    /// started, see [`Session::may_have_omemo_2`].
    asked_again: HashSet<BareJid>,
    /// The bundles published since the app started.
    bundles_published: HashSet<Version>,
}

/// Opens the account's OMEMO state, creating its key on first use.
pub fn open(ctx: &BackendContext) -> Result<Omemo> {
    let storage = &ctx.storage;
    let key = match storage.secret(&ctx.account, secret_keys::XMPP_OMEMO_KEY) {
        Some(hex) => from_hex(&hex).ok_or_else(|| anyhow!("the stored OMEMO key is invalid"))?,
        None => {
            let mut key = [0u8; 32];
            getrandom::fill(&mut key).map_err(|e| anyhow!("no random source: {e}"))?;
            let hex: String = key.iter().map(|b| format!("{b:02x}")).collect();
            storage.set_secret(&ctx.account, secret_keys::XMPP_OMEMO_KEY, &hex)?;
            key
        }
    };
    let dir = storage.account_dir(&ctx.account)?.join("omemo");
    Ok(Omemo::open(&dir, key)?)
}

fn from_hex(hex: &str) -> Option<[u8; 32]> {
    let bytes: Vec<u8> = (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(hex.get(i..i + 2)?, 16).ok())
        .collect::<Option<_>>()?;
    bytes.try_into().ok()
}

pub(crate) fn trust_to_core(trust: Trust) -> KeyTrust {
    match trust {
        Trust::Undecided => KeyTrust::Undecided,
        Trust::Blind => KeyTrust::Blind,
        Trust::Verified => KeyTrust::Verified,
        Trust::Untrusted => KeyTrust::Untrusted,
    }
}

fn trust_from_core(trust: KeyTrust) -> Trust {
    match trust {
        KeyTrust::Undecided => Trust::Undecided,
        KeyTrust::Blind => Trust::Blind,
        KeyTrust::Verified => Trust::Verified,
        KeyTrust::Untrusted => Trust::Untrusted,
    }
}

fn items_request(node: &str) -> Element {
    Element::builder("pubsub", ns::PUBSUB)
        .append(
            Element::builder("items", ns::PUBSUB)
                .attr(xml_ncname!("node").into(), node)
                .attr(xml_ncname!("max_items").into(), "1")
                .build(),
        )
        .build()
}

/// Asks for one item of a node: an OMEMO 2 bundle, by device id.
fn item_request(node: &str, id: &str) -> Element {
    Element::builder("pubsub", ns::PUBSUB)
        .append(
            Element::builder("items", ns::PUBSUB)
                .attr(xml_ncname!("node").into(), node)
                .append(
                    Element::builder("item", ns::PUBSUB)
                        .attr(xml_ncname!("id").into(), id)
                        .build(),
                )
                .build(),
        )
        .build()
}

/// A PEP publish whose node is readable by anyone, as OMEMO needs. The
/// OMEMO 2 bundles node keeps one item per device.
pub(crate) fn publish_request(
    node: &str,
    item_id: &str,
    item: Element,
    with_options: bool,
) -> Element {
    let mut pubsub = Element::builder("pubsub", ns::PUBSUB).append(
        Element::builder("publish", ns::PUBSUB)
            .attr(xml_ncname!("node").into(), node)
            .append(
                Element::builder("item", ns::PUBSUB)
                    .attr(xml_ncname!("id").into(), item_id)
                    .append(item)
                    .build(),
            )
            .build(),
    );
    if with_options {
        let field = |var: &str, value: &str, hidden: bool| {
            let mut field =
                Element::builder("field", ns::DATA_FORMS).attr(xml_ncname!("var").into(), var);
            if hidden {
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
                            true,
                        ))
                        .append(field("pubsub#access_model", "open", false))
                        .append_all(
                            matches!(node, oxml::BUNDLES_NODE_2 | crate::stickers::NS_STICKERS)
                                .then(|| field("pubsub#max_items", "max", false)),
                        )
                        .build(),
                )
                .build(),
        );
    }
    pubsub.build()
}

/// Whether a stanza child is about the message's content, so OMEMO 2
/// encrypts it.
fn is_content_element(element: &Element) -> bool {
    CONTENT_NAMESPACES.contains(&element.ns().as_str())
}

/// Random padding for an SCE envelope, 1 to 200 characters, so the
/// ciphertext's length says less about the message's.
fn padding() -> String {
    const CHARS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    let mut bytes = [0u8; 201];
    // Without randomness the padding is merely predictable.
    let _ = getrandom::fill(&mut bytes);
    let len = 1 + usize::from(bytes[0]) % 200;
    bytes[1..=len]
        .iter()
        .map(|b| char::from(CHARS[usize::from(*b) % CHARS.len()]))
        .collect()
}

/// The SCE envelope (XEP-0420) an OMEMO 2 message encrypts: the body and
/// the stanza's content elements, padding, and who it is from and to.
fn sce_envelope(stanza: &XmppMessage, body: &str, from: &BareJid, to: &BareJid) -> String {
    let jid_affix = |name: &str, jid: &BareJid| {
        Element::builder(name, NS_SCE)
            .attr(xml_ncname!("jid").into(), jid.as_str())
            .build()
    };
    let content = Element::builder("content", NS_SCE)
        .append(
            Element::builder("body", "jabber:client")
                .append(body)
                .build(),
        )
        .append_all(
            stanza
                .payloads
                .iter()
                .filter(|p| is_content_element(p))
                .cloned(),
        )
        .append_all(stanza.thread.clone().map(Element::from))
        .build();
    let envelope = Element::builder("envelope", NS_SCE)
        .append(content)
        .append(Element::builder("rpad", NS_SCE).append(padding()).build())
        .append(jid_affix("to", to))
        .append(jid_affix("from", from))
        .build();
    String::from(&envelope)
}

/// Puts a decrypted SCE envelope's content into `message`, after checking
/// its affixes: `from` must name the sender, and `to` the recipient (or
/// the room). Returns why not, if not.
fn open_envelope(
    message: &mut XmppMessage,
    envelope: &str,
    sender: Option<&BareJid>,
) -> Result<(), &'static str> {
    let envelope: Element = envelope
        .parse()
        .map_err(|_| "its encrypted content is not valid XML")?;
    if !envelope.is("envelope", NS_SCE) {
        return Err("its encrypted content is not an SCE envelope");
    }
    let affix = |name: &str| {
        envelope
            .get_child(name, NS_SCE)
            .and_then(|a| a.attr("jid"))
            .and_then(|j| j.parse::<Jid>().ok())
            .map(|j| j.to_bare())
    };
    if let (Some(from), Some(sender)) = (affix("from"), sender)
        && from != *sender
    {
        return Err("it claims to be from someone else");
    }
    if let Some(to) = affix("to") {
        let addressed = message.to.as_ref().map(|j| j.to_bare());
        let room = (message.type_ == tokio_xmpp::parsers::message::MessageType::Groupchat)
            .then(|| message.from.as_ref().map(|j| j.to_bare()))
            .flatten();
        let expected = [addressed, room];
        if expected.iter().all(Option::is_none) {
            // Nothing to compare with, as in some archived messages.
        } else if !expected.contains(&Some(to)) {
            return Err("it was meant for someone else");
        }
    }
    let content = envelope
        .get_child("content", NS_SCE)
        .ok_or("its encrypted content has no content")?;
    message.bodies.clear();
    for child in content.children() {
        if child.is("body", "jabber:client") {
            message.bodies.insert(Lang(String::new()), child.text());
        } else if child.is("thread", "jabber:client") {
            message.thread = Thread::try_from(child.clone()).ok();
        } else if !SERVER_NAMESPACES.contains(&child.ns().as_str()) {
            // What the envelope says wins over the same thing in the clear.
            message
                .payloads
                .retain(|p| !(p.name() == child.name() && p.ns() == child.ns()));
            message.payloads.push(child.clone());
        }
    }
    Ok(())
}

/// Shows a decrypted plaintext in `message`: the body of a legacy
/// message, or the envelope of an OMEMO 2 one, whose `from` must name
/// `sender` when given.
fn show_plaintext(
    message: &mut XmppMessage,
    version: Version,
    plaintext: String,
    sender: Option<&BareJid>,
) -> Incoming {
    // A file in the clear is not from inside: anyone on the way could have
    // put it there.
    message.payloads.retain(|p| !crate::sharing::is_sharing(p));
    match version {
        Version::Legacy => {
            message.bodies.clear();
            message.bodies.insert(Lang(String::new()), plaintext);
            Incoming::Decrypted
        }
        Version::Two => match open_envelope(message, &plaintext, sender) {
            Ok(()) => Incoming::Decrypted,
            Err(why) => {
                message.bodies.clear();
                message.bodies.insert(
                    Lang(String::new()),
                    format!("Could not read this encrypted message: {why}."),
                );
                Incoming::Failed
            }
        },
    }
}

/// The payload of the first item of a pubsub `<items/>` result or event.
fn first_item<'a>(items: &'a Element, ns: &str) -> Option<&'a Element> {
    items
        .children()
        .find(|c| c.is("item", ns))
        .and_then(|item| item.children().next())
}

fn error_text(error: &StanzaError) -> String {
    error
        .texts
        .values()
        .next()
        .cloned()
        .unwrap_or_else(|| format!("{:?}", error.defined_condition))
}

impl Session {
    fn omemo(&self) -> Option<&Omemo> {
        self.e2e.omemo.as_ref()
    }

    /// Never interpret an unreadable encryption preference as permission
    /// to send the user's content in plaintext.
    pub(crate) fn require_encryption_state(&self) -> Result<()> {
        anyhow::ensure!(
            self.omemo().is_some(),
            "Cannot send until OMEMO settings are available."
        );
        Ok(())
    }

    /// Whether it is known how to send to a conversation. Only a room that
    /// was joined says whether it is private, and so whether what the user
    /// writes there has to be encrypted.
    pub(crate) fn require_sendable(&self, to: &BareJid) -> Result<()> {
        self.require_encryption_state()?;
        anyhow::ensure!(
            self.rooms.get(to).is_none_or(|room| room.joined),
            "Not connected to that group chat yet. Try again in a moment."
        );
        Ok(())
    }

    /// Opens the OMEMO state once signed in.
    pub(crate) fn open_omemo(&mut self) {
        if self.e2e.omemo.is_some() {
            return;
        }
        match open(&self.ctx) {
            Ok(omemo) => {
                log::info!("OMEMO device {}", omemo.device_id());
                self.e2e.omemo = Some(omemo);
            }
            Err(e) => {
                self.ctx.events.error(format!(
                    "OMEMO encryption is unavailable: {e:#}. Sending is paused."
                ));
            }
        }
    }

    /// Opens the OMEMO state before there is a connection, for what is kept
    /// with it. If that fails, signing in tries again and tells the user.
    pub(crate) fn open_omemo_early(&mut self) {
        match open(&self.ctx) {
            Ok(omemo) => self.e2e.omemo = Some(omemo),
            Err(e) => log::warn!("opening the OMEMO state: {e:#}"),
        }
    }

    /// Stream setup: our own device lists, and our bundles if they changed.
    pub(crate) async fn omemo_stream_started(&mut self) -> Result<()> {
        self.e2e.fetched_lists.clear();
        self.e2e.fetched_bundles.clear();
        self.e2e.asked_again.clear();
        self.e2e.pushed_lists.clear();
        if self.e2e.omemo.is_none() {
            return Ok(());
        }
        let own = self.own.clone();
        self.fetch_device_lists(&own).await?;
        self.publish_bundles().await
    }

    /// Whether messages to `jid` are encrypted: as the user chose, or else
    /// when the contact, or a member of the private room, has OMEMO
    /// devices.
    pub(crate) fn encryption_enabled(&self, jid: &BareJid) -> bool {
        let Some(omemo) = self.omemo() else {
            return false;
        };
        // A room's occupant may be anyone: there is no one to encrypt to.
        if crate::pm::occupant(jid).is_some() {
            return false;
        }
        if let Some(room) = self.rooms.get(jid)
            && !room.private
        {
            // Turned on in a room that later turned out not to be private:
            // sending fails, rather than going out in plain text.
            return omemo.encryption(jid.as_str()) == Some(true);
        }
        omemo.encryption(jid.as_str()).unwrap_or_else(|| {
            self.encryption_targets(jid)
                .iter()
                .any(|target| omemo.has_devices(target.as_str()))
        })
    }

    /// Whose devices a message to `jid` is encrypted for, besides our
    /// own: the contact, or the members of a room.
    pub(crate) fn encryption_targets(&self, jid: &BareJid) -> Vec<BareJid> {
        match self.rooms.get(jid) {
            Some(room) => room.members.iter().cloned().collect(),
            None => vec![jid.clone()],
        }
    }

    async fn send_iq(&mut self, iq_id: String, iq: Iq, kind: OmemoIq) -> Result<()> {
        self.e2e.iqs.insert(iq_id, kind);
        self.send(iq.into()).await
    }

    /// Whether both device lists of `jid` were fetched since the stream
    /// started.
    fn lists_fetched(&self, jid: &BareJid) -> bool {
        Version::ALL
            .iter()
            .all(|&v| self.e2e.fetched_lists.contains(&(jid.clone(), v)))
    }

    /// Fetches both device lists of `jid`.
    async fn fetch_device_lists(&mut self, jid: &BareJid) -> Result<()> {
        for version in Version::ALL {
            self.fetch_device_list(jid, version).await?;
        }
        Ok(())
    }

    async fn fetch_device_list(&mut self, jid: &BareJid, version: Version) -> Result<()> {
        let key = (jid.clone(), version);
        self.e2e.fetched_lists.insert(key.clone());
        let pushes = self.e2e.pushed_lists.get(&key).copied().unwrap_or(0);
        let id = self.next_id("omemo-list");
        let iq = Iq::Get {
            from: None,
            to: (*jid != self.own).then(|| Jid::from(jid.clone())),
            id: id.clone(),
            payload: items_request(version.device_list_node()),
        };
        self.send_iq(id, iq, OmemoIq::DeviceList(jid.clone(), version, pushes))
            .await
    }

    /// Asks for the legacy bundle of a device, unless it is on its way.
    pub(crate) async fn fetch_legacy_bundle(&mut self, jid: &BareJid, device: u32) -> Result<()> {
        let mut iqs = self.e2e.iqs.values();
        let asked = iqs.any(
            |iq| matches!(iq, OmemoIq::Bundle(j, Version::Legacy, d) if j == jid && *d == device),
        );
        if asked {
            return Ok(());
        }
        self.fetch_bundle(jid, Version::Legacy, device).await
    }

    async fn fetch_bundle(&mut self, jid: &BareJid, version: Version, device: u32) -> Result<()> {
        self.e2e
            .fetched_bundles
            .insert((jid.clone(), version, device));
        let id = self.next_id("omemo-bundle");
        let payload = match version {
            Version::Legacy => items_request(&oxml::bundle_node(device)),
            Version::Two => item_request(oxml::BUNDLES_NODE_2, &device.to_string()),
        };
        let iq = Iq::Get {
            from: None,
            to: (*jid != self.own).then(|| Jid::from(jid.clone())),
            id: id.clone(),
            payload,
        };
        self.send_iq(id, iq, OmemoIq::Bundle(jid.clone(), version, device))
            .await
    }

    async fn publish(
        &mut self,
        node: String,
        item_id: String,
        item: Element,
        with_options: bool,
    ) -> Result<()> {
        log::debug!("{}: publishing {node}", self.own);
        let id = self.next_id("omemo-publish");
        let iq = Iq::Set {
            from: None,
            to: None,
            id: id.clone(),
            payload: publish_request(&node, &item_id, item.clone(), with_options),
        };
        self.send_iq(
            id,
            iq,
            OmemoIq::Publish {
                node,
                item_id,
                item,
                with_options,
            },
        )
        .await
    }

    /// Publishes the bundles that changed, or were not published since the
    /// app started.
    pub(crate) async fn publish_bundles(&mut self) -> Result<()> {
        for version in Version::ALL {
            let Some(omemo) = self.e2e.omemo.as_mut() else {
                return Ok(());
            };
            if !omemo.bundle_needs_publishing(version)
                && self.e2e.bundles_published.contains(&version)
            {
                continue;
            }
            let device = omemo.device_id();
            let item = oxml::bundle_element(&omemo.bundle(version));
            let (node, item_id) = match version {
                Version::Legacy => (oxml::bundle_node(device), "current".to_owned()),
                Version::Two => (oxml::BUNDLES_NODE_2.to_owned(), device.to_string()),
            };
            self.publish(node, item_id, item, true).await?;
        }
        Ok(())
    }

    /// Fetches what encrypting for `jid` still needs: the device lists,
    /// then the bundles of devices without a session, or with a legacy one
    /// although they have OMEMO 2.
    async fn prepare_keys(&mut self, jid: &BareJid) -> Result<()> {
        let unfetched: Vec<Version> = Version::ALL
            .into_iter()
            .filter(|&v| !self.e2e.fetched_lists.contains(&(jid.clone(), v)))
            .collect();
        if !unfetched.is_empty() {
            for version in unfetched {
                self.fetch_device_list(jid, version).await?;
            }
            return Ok(());
        }
        // With one list still on its way, a device in both would get a
        // legacy session first; its arrival calls this again.
        let listing = self
            .e2e
            .iqs
            .values()
            .any(|iq| matches!(iq, OmemoIq::DeviceList(j, ..) if j == jid));
        if listing {
            return Ok(());
        }
        let missing: Vec<(Version, u32)> = self
            .omemo()
            .map(|o| o.devices_without_session(jid.as_str()))
            .unwrap_or_default();
        for (version, device) in missing {
            let key = (jid.clone(), version, device);
            if !self.e2e.fetched_bundles.contains(&key) {
                self.fetch_bundle(jid, version, device).await?;
                continue;
            }
            // Fall back only once the OMEMO 2 bundle is known to be
            // unusable, not while it is still on its way.
            let fetching = self.e2e.iqs.values().any(
                |iq| matches!(iq, OmemoIq::Bundle(j, v, d) if *j == key.0 && *v == version && *d == device),
            );
            if version == Version::Two && !fetching {
                self.fall_back_to_legacy(jid, device).await?;
            }
        }
        Ok(())
    }

    /// A device whose OMEMO 2 bundle is missing gets a legacy session, if
    /// it lists itself there too and has none.
    async fn fall_back_to_legacy(&mut self, jid: &BareJid, device: u32) -> Result<()> {
        let listed = self.omemo().is_some_and(|o| {
            !o.has_session(jid.as_str(), device)
                && o.device_list(Version::Legacy, jid.as_str())
                    .is_some_and(|l| l.contains(&device))
        });
        let key = (jid.clone(), Version::Legacy, device);
        if listed && !self.e2e.fetched_bundles.contains(&key) {
            self.fetch_bundle(jid, Version::Legacy, device).await?;
        }
        Ok(())
    }

    /// Fetches the keys of a member of a private room.
    pub(crate) async fn prepare_member_keys(&mut self, jid: &BareJid) -> Result<()> {
        if self.omemo().is_none() {
            return Ok(());
        }
        self.prepare_keys(jid).await
    }

    /// Starts fetching keys for a conversation as it opens, so the first
    /// message need not wait.
    pub(crate) async fn conversation_opened(&mut self, jid: &BareJid) -> Result<()> {
        if !self.online || self.omemo().is_none() || self.rooms.get(jid).is_some_and(|r| !r.private)
        {
            return Ok(());
        }
        self.notify_security(jid);
        let group = self.rooms.contains_key(jid);
        for target in self.encryption_targets(jid) {
            let has_devices = self.omemo().is_some_and(|o| o.has_devices(target.as_str()));
            let asking = self.e2e.iqs.values().any(|iq| iq.waits_for(&target));
            if group && !has_devices && !asking {
                // Members who are not contacts push no device lists to us:
                // ask again.
                self.fetch_device_lists(&target).await?;
            } else if self.encryption_enabled(jid) || !self.lists_fetched(&target) {
                self.prepare_keys(&target).await?;
            }
        }
        let own = self.own.clone();
        self.prepare_keys(&own).await
    }

    /// Whether `jid` had legacy OMEMO alone when asked, and may have had
    /// OMEMO 2 since: clients publish one list after the other, and those
    /// who are not contacts push neither to us.
    fn may_have_omemo_2(&self, jid: &BareJid) -> bool {
        let key = |version| (jid.clone(), version);
        self.e2e.fetched_lists.contains(&key(Version::Two))
            && !self.e2e.pushed_lists.contains_key(&key(Version::Legacy))
            && self.omemo().is_some_and(|o| {
                let listed = |version| {
                    o.device_list(version, jid.as_str())
                        .is_some_and(|list| !list.is_empty())
                };
                listed(Version::Legacy) && !listed(Version::Two)
            })
    }

    /// Queues an encrypted message and sends it once its keys are known.
    pub(crate) async fn queue_encrypted(&mut self, send: QueuedSend) -> Result<()> {
        let targets = self.encryption_targets(&send.to);
        self.e2e.queue.push(send);
        for target in targets {
            // A contact without known devices may have published some
            // since; ask again rather than fail on a missed push.
            let no_devices = self
                .omemo()
                .is_some_and(|o| !o.has_devices(target.as_str()));
            if no_devices && !self.e2e.iqs.values().any(|iq| iq.waits_for(&target)) {
                self.fetch_device_lists(&target).await?;
            } else if self.may_have_omemo_2(&target) && self.e2e.asked_again.insert(target.clone())
            {
                self.fetch_device_list(&target, Version::Two).await?;
            }
            self.prepare_keys(&target).await?;
        }
        let own = self.own.clone();
        self.prepare_keys(&own).await?;
        self.pump_queue().await
    }

    /// Sends the queued messages whose key fetches finished or timed out.
    pub(crate) async fn pump_queue(&mut self) -> Result<()> {
        let now = Instant::now();
        let own = self.own.clone();
        let mut ready = Vec::new();
        let mut i = 0;
        while i < self.e2e.queue.len() {
            let send = &self.e2e.queue[i];
            let targets = self.encryption_targets(&send.to);
            let waiting = self
                .e2e
                .iqs
                .values()
                .any(|iq| targets.iter().any(|t| iq.waits_for(t)) || iq.waits_for(&own));
            if !waiting || now >= send.deadline {
                ready.push(self.e2e.queue.remove(i));
            } else {
                i += 1;
            }
        }
        for send in ready {
            self.send_encrypted(send).await;
        }
        Ok(())
    }

    async fn send_encrypted(&mut self, send: QueuedSend) {
        let QueuedSend {
            to,
            id,
            mut stanza,
            body,
            then,
            ..
        } = send;
        let own = self.own.clone();
        let group = self.rooms.contains_key(&to);
        let targets = self.encryption_targets(&to);
        let envelope = sce_envelope(&stanza, &body, &own, &to);
        let encrypted = (|| {
            let omemo = self
                .e2e
                .omemo
                .as_mut()
                .ok_or_else(|| anyhow!("OMEMO is unavailable"))?;
            let mut jids: Vec<&str> = targets.iter().map(|t| t.as_str()).collect();
            jids.push(own.as_str());
            let recipients = omemo.recipients(&jids);
            if !recipients
                .iter()
                .any(|r| targets.iter().any(|t| t.as_str() == r.jid))
            {
                if group {
                    anyhow::bail!(
                        "No member of {to} has OMEMO keys you trust, so the message cannot \
                         be encrypted. Check the encryption settings of this chat."
                    );
                }
                anyhow::bail!(
                    "None of {to}'s devices can be encrypted for: they have no OMEMO keys, \
                     or none you trust. Check the encryption settings of this chat."
                );
            }
            // One element per version some device needs, each keeping
            // what it encrypted for reloads from the archive.
            let mut elements = Vec::new();
            for version in Version::ALL {
                if !recipients.iter().any(|r| r.version == version) {
                    continue;
                }
                let plaintext = match version {
                    Version::Legacy => body.clone(),
                    Version::Two => envelope.clone(),
                };
                let encrypted = omemo.encrypt(version, &recipients, Some(plaintext.as_bytes()))?;
                if let Some(key) = cache_key(&encrypted) {
                    omemo.remember(key, plaintext);
                }
                elements.push(encrypted);
            }
            anyhow::Ok(elements)
        })();
        let elements = match encrypted {
            Ok(e) => e,
            Err(e) => {
                self.show_state(&to, &id, MessageState::Failed);
                self.ctx.events.error(format!("{e:#}"));
                return;
            }
        };
        let legacy = elements.iter().any(|e| e.version == Version::Legacy);
        if !legacy {
            // The envelope carries corrections, replies and the thread;
            // without legacy recipients they need not go in the clear.
            stanza.payloads.retain(|p| !is_content_element(p));
            stanza.thread = None;
        } else {
            // Legacy recipients learn that the text is hidden, but the
            // server does not learn from the hint what it is about, nor
            // whom it mentions: they find their nickname in the text.
            // Nor does it get a file's key, which they find in the link.
            stanza
                .payloads
                .retain(|p| !crate::mention::is_mention(p) && !crate::sharing::is_sharing(p));
            for payload in &mut stanza.payloads {
                if payload.is("spoiler", crate::spoiler::NS_SPOILER) {
                    *payload = crate::spoiler::element("");
                }
            }
        }
        for element in &elements {
            stanza.payloads.push(oxml::encrypted_element(element));
        }
        stanza.payloads.push(hint("store"));
        stanza.payloads.push(
            Element::builder("encryption", ns::EME)
                .attr(
                    xml_ncname!("namespace").into(),
                    if legacy { oxml::NS } else { oxml::NS_2 },
                )
                .attr(xml_ncname!("name").into(), "OMEMO")
                .build(),
        );
        // Legacy OMEMO wants a body for clients without it; SCE forbids one
        // (XEP-0420 §7).
        if legacy {
            stanza
                .bodies
                .insert(Lang(String::new()), oxml::FALLBACK_BODY.to_owned());
        }
        match self.send(stanza.into()).await {
            Ok(()) => {
                self.pending.insert(id.clone(), to.clone());
                // Group messages stay "sending" until the room reflects them.
                if !group {
                    self.show_state(&to, &id, MessageState::Sent);
                }
                if let Some(then) = then {
                    Box::pin(self.send_encrypted(*then)).await;
                }
            }
            Err(_) => self.show_state(&to, &id, MessageState::Failed),
        }
    }

    /// Handles the answer to an OMEMO IQ.
    pub(crate) async fn on_omemo_iq(
        &mut self,
        kind: OmemoIq,
        result: Result<Option<Element>, StanzaError>,
    ) -> Result<()> {
        log::debug!("{}: OMEMO IQ answered: {}", self.own, kind.describe());
        match kind {
            OmemoIq::DeviceList(jid, version, pushes) => {
                let pushed = self.e2e.pushed_lists.get(&(jid.clone(), version));
                if pushed.copied().unwrap_or(0) != pushes {
                    // A push since the fetch was sent is newer than its answer.
                    log::debug!("dropping a stale OMEMO device list of {jid}");
                    return self.device_list_settled(&jid).await;
                }
                // Only a missing node or item means "no devices". Anything
                // else keeps the list known before, so a passing error can
                // neither drop our other devices from our own list when we
                // republish it, nor make a contact look unencrypted.
                let list = match &result {
                    Ok(Some(pubsub)) => {
                        match pubsub
                            .get_child("items", ns::PUBSUB)
                            .and_then(|items| first_item(items, ns::PUBSUB))
                        {
                            Some(list) => oxml::parse_device_list(list).ok(),
                            None => Some(Vec::new()),
                        }
                    }
                    Ok(None) => Some(Vec::new()),
                    Err(e) if e.defined_condition == DefinedCondition::ItemNotFound => {
                        Some(Vec::new())
                    }
                    Err(_) => None,
                };
                match list {
                    Some(list) => self.on_device_list(jid, version, list).await?,
                    None => {
                        let why = match &result {
                            Err(e) => error_text(e),
                            Ok(_) => "malformed list".to_owned(),
                        };
                        log::warn!("{version:?} OMEMO device list of {jid}: {why}");
                        self.device_list_settled(&jid).await?;
                    }
                }
            }
            OmemoIq::Bundle(jid, version, device) => {
                let item_id = device.to_string();
                let bundle = match &result {
                    Ok(Some(pubsub)) => pubsub
                        .get_child("items", ns::PUBSUB)
                        .and_then(|items| match version {
                            Version::Legacy => first_item(items, ns::PUBSUB),
                            // One node holds every device's bundle.
                            Version::Two => items
                                .children()
                                .find(|c| {
                                    c.is("item", ns::PUBSUB) && c.attr("id") == Some(&item_id)
                                })
                                .and_then(|item| item.children().next()),
                        })
                        .ok_or_else(|| anyhow!("empty bundle"))
                        .and_then(|b| Ok(oxml::parse_bundle(b)?)),
                    Ok(None) => Err(anyhow!("empty bundle")),
                    Err(e) => Err(anyhow!("{}", error_text(e))),
                };
                let built = bundle.and_then(|bundle| {
                    let omemo = self
                        .e2e
                        .omemo
                        .as_mut()
                        .ok_or_else(|| anyhow!("OMEMO is unavailable"))?;
                    if bundle.version != version {
                        anyhow::bail!("a bundle of the other OMEMO version");
                    }
                    Ok(omemo.build_session(jid.as_str(), device, &bundle)?)
                });
                let usable = built.is_ok();
                match built {
                    Ok(()) => self.security_changed(&jid),
                    Err(e) => {
                        log::info!("no {version:?} OMEMO session with {jid}/{device}: {e:#}");
                        if version == Version::Two {
                            self.fall_back_to_legacy(&jid, device).await?;
                        }
                    }
                }
                self.pump_queue().await?;
                if version == Version::Legacy {
                    self.call_key_came(&jid, device, usable).await?;
                }
            }
            OmemoIq::Publish {
                node,
                item_id,
                item,
                with_options,
            } => match result {
                Ok(_) => {
                    let bundle = if node.starts_with("eu.siacs.conversations.axolotl.bundles:") {
                        Some(Version::Legacy)
                    } else if node == oxml::BUNDLES_NODE_2 {
                        Some(Version::Two)
                    } else {
                        None
                    };
                    if let Some(version) = bundle {
                        self.e2e.bundles_published.insert(version);
                        if let Some(omemo) = self.e2e.omemo.as_mut() {
                            omemo.bundle_published(version)?;
                        }
                    }
                }
                // Servers without publish options (or with a node set up
                // otherwise) refuse them; publish without.
                Err(e) if with_options => {
                    log::info!("publishing {node} with options failed: {}", error_text(&e));
                    self.publish(node, item_id, item, false).await?;
                }
                // Legacy OMEMO still works without OMEMO 2's nodes.
                Err(e) if node.starts_with(oxml::NS_2) => {
                    log::warn!("could not publish {node}: {}", error_text(&e));
                }
                Err(e) => {
                    self.ctx.events.error(format!(
                        "Could not publish your OMEMO keys: {}",
                        error_text(&e)
                    ));
                }
            },
        }
        Ok(())
    }

    /// A device list arrived, fetched or pushed.
    async fn on_device_list(
        &mut self,
        jid: BareJid,
        version: Version,
        list: Vec<u32>,
    ) -> Result<()> {
        log::debug!("{}: {version:?} device list of {jid}: {list:?}", self.own);
        let Some(omemo) = self.e2e.omemo.as_mut() else {
            return Ok(());
        };
        omemo.set_device_list(version, jid.as_str(), list.clone())?;
        // Once a contact has OMEMO, keep encrypting to them unless the user
        // turns it off: losing their device list must make sending fail,
        // not quietly fall back to plain text.
        if jid != self.own && !list.is_empty() && omemo.encryption(jid.as_str()).is_none() {
            omemo.set_encryption(jid.as_str(), true)?;
        }
        let own_device = omemo.device_id();
        if jid == self.own {
            if !list.contains(&own_device) {
                let mut ids = list;
                ids.push(own_device);
                self.publish(
                    version.device_list_node().to_owned(),
                    "current".to_owned(),
                    oxml::device_list_element(version, ids),
                    true,
                )
                .await?;
            }
            let open: Vec<BareJid> = self.open.iter().cloned().collect();
            for conversation in open {
                self.notify_security(&conversation);
            }
        } else {
            self.mark_encrypted(&jid);
            // A member's keys can turn encryption on in their private rooms,
            // where it then stays on.
            for room in self.rooms_with_member(&jid) {
                let private = self.rooms.get(&room).is_some_and(|r| r.private);
                if let Some(omemo) = self.e2e.omemo.as_mut()
                    && private
                    && !list.is_empty()
                    && omemo.encryption(room.as_str()).is_none()
                {
                    omemo.set_encryption(room.as_str(), true)?;
                    self.update_room(&room);
                }
            }
            self.security_changed(&jid);
        }
        self.device_list_settled(&jid).await
    }

    /// A device list of `jid` arrived or its fetch ended: fetch the bundles
    /// a queued message (or our own account) needs, and send what is ready.
    async fn device_list_settled(&mut self, jid: &BareJid) -> Result<()> {
        let waiting = *jid == self.own
            || self
                .e2e
                .queue
                .iter()
                .any(|q| self.encryption_targets(&q.to).contains(jid));
        if waiting {
            self.prepare_keys(jid).await?;
        }
        self.pump_queue().await
    }

    /// Handles a PEP notification; `true` if it was one.
    pub(crate) async fn on_pep_event(&mut self, message: &XmppMessage) -> Result<bool> {
        let Some(event) = message
            .payloads
            .iter()
            .find(|p| p.is("event", ns::PUBSUB_EVENT))
        else {
            return Ok(false);
        };
        let from = message
            .from
            .as_ref()
            .map(|f| f.to_bare())
            .unwrap_or_else(|| self.own.clone());
        let items = event.get_child("items", ns::PUBSUB_EVENT);
        let version = items.and_then(|items| {
            Version::ALL
                .into_iter()
                .find(|v| items.attr("node") == Some(v.device_list_node()))
        });
        if let (Some(items), Some(version)) = (items, version) {
            // An event without an item retracted the list; a malformed one
            // is ignored.
            let list = match first_item(items, ns::PUBSUB_EVENT) {
                Some(list) => oxml::parse_device_list(list).ok(),
                None => Some(Vec::new()),
            };
            if let Some(list) = list {
                let key = (from.clone(), version);
                self.e2e.fetched_lists.insert(key.clone());
                *self.e2e.pushed_lists.entry(key).or_default() += 1;
                self.on_device_list(from, version, list).await?;
            } else {
                log::warn!("ignoring a malformed OMEMO device list from {from}");
            }
        }
        Ok(true)
    }

    /// Decrypts an OMEMO message in place: the body (and, for OMEMO 2, the
    /// other encrypted content) becomes the plaintext, or the body becomes
    /// a note on why it cannot be read, as for one encrypted in another way.
    /// `sender` is the real address of who sent it, unknown for room
    /// occupants whose address is hidden. After messages that are
    /// `archived`, [`Self::save_omemo_history`] is due.
    pub(crate) async fn decrypt_incoming(
        &mut self,
        message: &mut XmppMessage,
        sender: Option<&BareJid>,
        archived: bool,
    ) -> Incoming {
        let is_encrypted =
            |p: &Element| p.is("encrypted", oxml::NS) || p.is("encrypted", oxml::NS_2);
        let elements: Vec<Element> = message
            .payloads
            .iter()
            .filter(|p| is_encrypted(p))
            .cloned()
            .collect();
        let set_body = |message: &mut XmppMessage, body: String| {
            message.bodies.clear();
            message.bodies.insert(Lang(String::new()), body);
        };
        if elements.is_empty() {
            let Some(note) = crate::unknown_encryption::note(message) else {
                return Incoming::Plain;
            };
            set_body(message, note);
            return Incoming::Failed;
        }
        message.payloads.retain(|p| !is_encrypted(p));
        let mut parsed = Vec::new();
        let mut parse_error = None;
        for element in &elements {
            match oxml::parse_encrypted(element) {
                Ok(e) => parsed.push(e),
                Err(e) => parse_error = Some(e),
            }
        }
        if parsed.is_empty() {
            let e = parse_error.expect("an element failed to parse");
            set_body(
                message,
                format!("Could not read this encrypted message: {e}"),
            );
            return Incoming::Failed;
        }
        let Some(omemo) = self.e2e.omemo.as_mut() else {
            set_body(
                message,
                "Encrypted with OMEMO, which is unavailable on this device.".into(),
            );
            return Incoming::Failed;
        };
        // Read before, or sent from here: the archive copy needs no keys.
        let cached = parsed.iter().find_map(|e| {
            let key = cache_key(e)?;
            Some((e.version, omemo.cached(&key)?.to_owned()))
        });
        if let Some((version, plaintext)) = cached {
            return show_plaintext(message, version, plaintext, None);
        }
        let Some(sender) = sender else {
            set_body(
                message,
                "Could not tell who sent this encrypted message, so it cannot be decrypted.".into(),
            );
            return Incoming::Failed;
        };
        // The element with a key for this device, OMEMO 2 first.
        let own_device = omemo.device_id();
        let own = self.own.as_str();
        for encrypted in &mut parsed {
            encrypted.keys.retain(|k| k.jid.is_empty() || k.jid == own);
        }
        parsed.sort_by_key(|e| std::cmp::Reverse(e.version));
        let index = parsed
            .iter()
            .position(|e| e.keys.iter().any(|k| k.rid == own_device))
            .unwrap_or(0);
        let encrypted = parsed.swap_remove(index);
        let key = cache_key(&encrypted);
        let result = if archived {
            omemo.decrypt_archived(sender.as_str(), &encrypted)
        } else {
            omemo.decrypt(sender.as_str(), &encrypted)
        };
        match result {
            Ok(decrypted) => {
                if decrypted.republish
                    && let Err(e) = self.publish_bundles().await
                {
                    log::warn!("republishing the OMEMO bundles: {e:#}");
                }
                self.notify_security(sender);
                match decrypted.plaintext {
                    Some(plaintext) => {
                        if let (Some(key), Some(omemo)) = (key, self.e2e.omemo.as_mut()) {
                            omemo.remember(key, plaintext.clone());
                        }
                        show_plaintext(message, decrypted.version, plaintext, Some(sender))
                    }
                    None => Incoming::KeysOnly,
                }
            }
            Err(_) if encrypted.payload.is_none() => Incoming::KeysOnly,
            Err(caelum_omemo::Error::NotForThisDevice)
                if *sender == self.own && encrypted.sid == own_device =>
            {
                set_body(
                    message,
                    "Sent encrypted from this device before its text was kept.".into(),
                );
                Incoming::Failed
            }
            Err(caelum_omemo::Error::NotForThisDevice) => {
                set_body(
                    message,
                    "This message was not encrypted for this device.".into(),
                );
                Incoming::Failed
            }
            Err(e) => {
                log::info!("OMEMO message from {sender}/{}: {e}", encrypted.sid);
                set_body(message, format!("Could not decrypt this message: {e}"));
                Incoming::Failed
            }
        }
    }

    /// Writes what is new in the cache of decrypted bodies, then what
    /// archived messages changed in the state: only with the bodies kept
    /// may the keys that read them go.
    pub(crate) fn save_omemo_history(&mut self) {
        if let Some(omemo) = self.e2e.omemo.as_mut() {
            if let Err(e) = omemo.save_history() {
                log::warn!("saving OMEMO history: {e}");
            } else if let Err(e) = omemo.save_unsaved() {
                log::warn!("saving the OMEMO state: {e}");
            }
        }
        if let Some(omemo) = &self.e2e.omemo {
            self.search.index.save(omemo);
            self.threads.index.save(omemo);
        }
    }

    /// Keeps a contact's lock icon in step with its encryption.
    pub(crate) fn mark_encrypted(&mut self, jid: &BareJid) {
        let encrypted = self.encryption_enabled(jid);
        if let Some(conversation) = self.roster.get_mut(jid)
            && conversation.encrypted != encrypted
        {
            conversation.encrypted = encrypted;
            let conversation = conversation.clone();
            self.ctx
                .events
                .send(RoomEvent::ConversationUpserted(conversation));
        }
    }

    fn security(&self, jid: &BareJid) -> Option<ConversationSecurity> {
        let omemo = self.omemo()?;
        // Rooms that are not private have no OMEMO, unless it was turned on
        // when they seemed to be.
        if self.rooms.get(jid).is_some_and(|r| !r.private)
            && omemo.encryption(jid.as_str()) != Some(true)
        {
            return None;
        }
        let targets = self.encryption_targets(jid);
        let keys = |owner: &BareJid| -> Vec<DeviceKey> {
            omemo
                .devices(owner.as_str())
                .into_iter()
                .map(|d| DeviceKey {
                    owner: owner.to_string(),
                    device: d.id.to_string(),
                    fingerprint: d.fingerprint,
                    trust: trust_to_core(d.trust),
                    active: d.active,
                })
                .collect()
        };
        let mut devices: Vec<DeviceKey> = targets.iter().flat_map(keys).collect();
        devices.extend(keys(&self.own));
        Some(ConversationSecurity {
            conversation: ConversationId(jid.to_string()),
            enabled: self.encryption_enabled(jid),
            available: targets
                .iter()
                .any(|target| omemo.has_devices(target.as_str())),
            own_device: omemo.device_id().to_string(),
            own_fingerprint: omemo.fingerprint(),
            devices,
        })
    }

    /// Tells the UI about a conversation's encryption, if it is open.
    pub(crate) fn notify_security(&self, jid: &BareJid) {
        if !self.open.contains(jid) {
            return;
        }
        if let Some(security) = self.security(jid) {
            self.ctx.events.send(EncryptionEvent::Security(security));
        }
    }

    /// Someone's keys changed: update their chat and the rooms they are a
    /// member of.
    pub(crate) fn security_changed(&self, jid: &BareJid) {
        self.notify_security(jid);
        for room in self.rooms_with_member(jid) {
            self.notify_security(&room);
        }
    }

    pub(crate) async fn set_encryption(&mut self, jid: BareJid, enabled: bool) -> Result<()> {
        if enabled && self.rooms.get(&jid).is_some_and(|r| !r.private) {
            anyhow::bail!(
                "OMEMO works only in private rooms: members-only, and showing everyone's \
                 address to members."
            );
        }
        let omemo = self
            .e2e
            .omemo
            .as_mut()
            .ok_or_else(|| anyhow!("OMEMO is unavailable on this device"))?;
        omemo.set_encryption(jid.as_str(), enabled)?;
        if self.rooms.contains_key(&jid) {
            self.update_room(&jid);
        } else {
            self.mark_encrypted(&jid);
        }
        self.notify_security(&jid);
        if enabled {
            for target in self.encryption_targets(&jid) {
                self.prepare_keys(&target).await?;
            }
        }
        Ok(())
    }

    pub(crate) fn set_key_trust(
        &mut self,
        conversation: BareJid,
        owner: &str,
        device: &str,
        trust: KeyTrust,
    ) -> Result<()> {
        let device: u32 = device.parse().map_err(|_| anyhow!("unknown device"))?;
        let omemo = self
            .e2e
            .omemo
            .as_mut()
            .ok_or_else(|| anyhow!("OMEMO is unavailable on this device"))?;
        omemo.set_trust(owner, device, trust_from_core(trust))?;
        self.notify_security(&conversation);
        Ok(())
    }

    /// The queue waits for keys at most this long.
    pub(crate) fn key_deadline() -> Instant {
        Instant::now() + KEY_WAIT
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn publish_requests_carry_open_access() {
        let xml = String::from(&publish_request(
            oxml::DEVICE_LIST_NODE,
            "current",
            oxml::device_list_element(Version::Legacy, [1]),
            true,
        ));
        assert!(xml.contains("pubsub#access_model"));
        assert!(xml.contains("<value>open</value>"));
        assert!(xml.contains("id='current'"));
        assert!(!xml.contains("pubsub#max_items"));
        let plain = String::from(&publish_request(
            "n",
            "current",
            oxml::device_list_element(Version::Legacy, [1]),
            false,
        ));
        assert!(!plain.contains("publish-options"));
        // The OMEMO 2 bundles node keeps every device's bundle.
        let bundles = String::from(&publish_request(
            oxml::BUNDLES_NODE_2,
            "4223",
            Element::builder("bundle", oxml::NS_2).build(),
            true,
        ));
        assert!(bundles.contains("pubsub#max_items"));
        assert!(bundles.contains("<value>max</value>"));
        assert!(bundles.contains("id='4223'"));
    }

    fn message(from: &str, to: &str, groupchat: bool) -> XmppMessage {
        let mut message = XmppMessage::new(Some(to.parse::<Jid>().unwrap()));
        message.from = Some(from.parse().unwrap());
        if groupchat {
            message.type_ = tokio_xmpp::parsers::message::MessageType::Groupchat;
        }
        message
    }

    fn bare(jid: &str) -> BareJid {
        jid.parse().unwrap()
    }

    #[test]
    fn envelopes_carry_the_content_and_who_it_is_for() {
        let mut outgoing = message("romeo@montague.lit/phone", "juliet@capulet.lit", false);
        let correction = Element::builder("replace", "urn:xmpp:message-correct:0")
            .attr(xml_ncname!("id").into(), "m1")
            .build();
        outgoing.payloads.push(correction.clone());
        outgoing.thread = Some(Thread {
            parent: None,
            id: "t1".into(),
        });
        outgoing
            .payloads
            .push(Element::builder("markable", "urn:xmpp:chat-markers:0").build());
        let envelope = sce_envelope(
            &outgoing,
            "fixed <text> & all",
            &bare("romeo@montague.lit"),
            &bare("juliet@capulet.lit"),
        );
        assert!(!envelope.contains("markable"), "markers stay outside");

        // Juliet receives it, with a stale correction in the clear.
        let mut incoming = message(
            "romeo@montague.lit/phone",
            "juliet@capulet.lit/tablet",
            false,
        );
        incoming.payloads.push(
            Element::builder("replace", "urn:xmpp:message-correct:0")
                .attr(xml_ncname!("id").into(), "forged")
                .build(),
        );
        open_envelope(&mut incoming, &envelope, Some(&bare("romeo@montague.lit"))).unwrap();
        assert_eq!(incoming.thread, outgoing.thread);
        assert_eq!(
            incoming.bodies.values().next().unwrap(),
            "fixed <text> & all"
        );
        let replaces: Vec<&Element> = incoming
            .payloads
            .iter()
            .filter(|p| p.is("replace", "urn:xmpp:message-correct:0"))
            .collect();
        assert_eq!(replaces, vec![&correction]);

        // From someone else, or meant for someone else: refused.
        let mut wrong = message("tybalt@capulet.lit/x", "juliet@capulet.lit", false);
        assert!(open_envelope(&mut wrong, &envelope, Some(&bare("tybalt@capulet.lit"))).is_err());
        let mut elsewhere = message("romeo@montague.lit/phone", "nurse@capulet.lit", false);
        assert!(
            open_envelope(&mut elsewhere, &envelope, Some(&bare("romeo@montague.lit"))).is_err()
        );
        assert!(open_envelope(&mut incoming, "<body>not sce</body>", None).is_err());
    }

    #[test]
    fn room_envelopes_name_the_room() {
        let room = bare("chamber@rooms.capulet.lit");
        let envelope = sce_envelope(
            &message("juliet@capulet.lit/t", room.as_str(), true),
            "hi all",
            &bare("juliet@capulet.lit"),
            &room,
        );
        let mut incoming = message(
            "chamber@rooms.capulet.lit/Juliet",
            "romeo@montague.lit/phone",
            true,
        );
        open_envelope(&mut incoming, &envelope, Some(&bare("juliet@capulet.lit"))).unwrap();
        assert_eq!(incoming.bodies.values().next().unwrap(), "hi all");
    }

    #[test]
    fn server_elements_inside_an_envelope_are_ignored() {
        let envelope = "<envelope xmlns='urn:xmpp:sce:1'><content>\
            <body xmlns='jabber:client'>hi</body>\
            <no-store xmlns='urn:xmpp:hints'/>\
            <origin-id xmlns='urn:xmpp:sid:0' id='fake'/>\
            </content><rpad>x</rpad></envelope>";
        let mut incoming = message("romeo@montague.lit/phone", "juliet@capulet.lit", false);
        open_envelope(&mut incoming, envelope, None).unwrap();
        assert!(incoming.payloads.is_empty());
        assert_eq!(incoming.bodies.values().next().unwrap(), "hi");
    }

    #[test]
    fn padding_varies() {
        let pads: HashSet<String> = (0..20).map(|_| padding()).collect();
        assert!(pads.len() > 1);
        assert!(pads.iter().all(|p| (1..=200).contains(&p.len())));
    }

    #[test]
    fn device_list_events_are_read() {
        let event: Element = "<event xmlns='http://jabber.org/protocol/pubsub#event'>
              <items node='eu.siacs.conversations.axolotl.devicelist'>
                <item id='current'>
                  <list xmlns='eu.siacs.conversations.axolotl'>
                    <device id='12345'/><device id='4223'/>
                  </list>
                </item>
              </items>
            </event>"
            .parse()
            .unwrap();
        let items = event.get_child("items", ns::PUBSUB_EVENT).unwrap();
        let list = oxml::parse_device_list(first_item(items, ns::PUBSUB_EVENT).unwrap()).unwrap();
        assert_eq!(list, vec![12345, 4223]);
    }

    #[test]
    fn hex_keys_round_trip() {
        let hex = "00ff".repeat(16);
        let key = from_hex(&hex).unwrap();
        assert_eq!(key[0], 0);
        assert_eq!(key[1], 0xff);
        assert!(from_hex("abc").is_none());
        assert!(from_hex(&"zz".repeat(32)).is_none());
    }
}
