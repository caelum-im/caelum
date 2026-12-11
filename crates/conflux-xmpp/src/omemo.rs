//! OMEMO for one session (XEP-0384 version 0.3, as Conversations, Dino,
//! Gajim and Monal speak it): device lists and bundles over PEP,
//! encrypting messages to contacts and to private rooms (XEP-0384 §5.6),
//! and decrypting incoming ones.
//!
//! Sending may have to wait for a contact's device list and bundles, so an
//! encrypted message is queued until its key fetches finish or time out.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use conflux_core::{
    BackendContext, BackendEvent, ConversationId, ConversationSecurity, DeviceKey, KeyTrust,
    MessageState, secret_keys,
};
use conflux_omemo::{Omemo, Trust, cache_key, xml as oxml};
use tokio_xmpp::jid::{BareJid, Jid};
use tokio_xmpp::minidom::Element;
use tokio_xmpp::minidom::rxml::xml_ncname;
use tokio_xmpp::parsers::iq::Iq;
use tokio_xmpp::parsers::message::{Lang, Message as XmppMessage};
use tokio_xmpp::parsers::ns;
use tokio_xmpp::parsers::stanza_error::{DefinedCondition, StanzaError};

use crate::{Session, hint};

/// Advertised so the server pushes device list changes (XEP-0163).
pub const DEVICE_LIST_NOTIFY: &str = "eu.siacs.conversations.axolotl.devicelist+notify";
/// How long an encrypted message waits for device lists and bundles.
const KEY_WAIT: Duration = Duration::from_secs(15);

/// An OMEMO-related IQ in flight.
pub enum OmemoIq {
    /// A device list fetch, with the number of pushed lists of that JID
    /// seen when it was sent.
    DeviceList(BareJid, u64),
    Bundle(BareJid, u32),
    Publish {
        node: String,
        item: Element,
        with_options: bool,
    },
}

impl OmemoIq {
    fn describe(&self) -> String {
        match self {
            OmemoIq::DeviceList(jid, _) => format!("device list of {jid}"),
            OmemoIq::Bundle(jid, device) => format!("bundle of {jid}/{device}"),
            OmemoIq::Publish { node, .. } => format!("publish {node}"),
        }
    }

    fn waits_for(&self, jid: &BareJid) -> bool {
        matches!(self, OmemoIq::DeviceList(j, _) | OmemoIq::Bundle(j, _) if j == jid)
    }
}

/// A message to encrypt once its recipients' keys are known.
pub struct QueuedSend {
    pub to: BareJid,
    pub id: String,
    /// The stanza without body.
    pub stanza: XmppMessage,
    pub body: String,
    pub deadline: Instant,
}

/// What became of an incoming message's encryption.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Incoming {
    /// Not an OMEMO message.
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
    fetched_lists: HashSet<BareJid>,
    /// How many device lists of each JID arrived by push, so a fetch
    /// answered after a newer push does not overwrite it.
    pushed_lists: std::collections::HashMap<BareJid, u64>,
    /// Bundles fetched since the stream started, so a missing one is not
    /// asked for with every message.
    fetched_bundles: HashSet<(BareJid, u32)>,
    /// The bundle was published since the app started.
    bundle_published: bool,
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

fn trust_to_core(trust: Trust) -> KeyTrust {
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

/// A PEP publish whose node is readable by anyone, as OMEMO needs.
fn publish_request(node: &str, item: Element, with_options: bool) -> Element {
    let mut pubsub = Element::builder("pubsub", ns::PUBSUB).append(
        Element::builder("publish", ns::PUBSUB)
            .attr(xml_ncname!("node").into(), node)
            .append(
                Element::builder("item", ns::PUBSUB)
                    .attr(xml_ncname!("id").into(), "current")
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
                        .build(),
                )
                .build(),
        );
    }
    pubsub.build()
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

    /// Opens the OMEMO state once signed in. Failure leaves encryption off
    /// for this session and says why.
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
                    "OMEMO encryption is unavailable: {e:#}. Messages are sent unencrypted."
                ));
            }
        }
    }

    /// Stream setup: our own device list, and our bundle if it changed.
    pub(crate) async fn omemo_stream_started(&mut self) -> Result<()> {
        self.e2e.fetched_lists.clear();
        self.e2e.fetched_bundles.clear();
        self.e2e.pushed_lists.clear();
        if self.e2e.omemo.is_none() {
            return Ok(());
        }
        let own = self.own.clone();
        self.fetch_device_list(&own).await?;
        let needed = self
            .e2e
            .omemo
            .as_mut()
            .is_some_and(|o| o.bundle_needs_publishing());
        if needed || !self.e2e.bundle_published {
            self.publish_bundle().await?;
        }
        Ok(())
    }

    /// Whether messages to `jid` are encrypted: as the user chose, or else
    /// when the contact, or a member of the private room, has OMEMO
    /// devices.
    pub(crate) fn encryption_enabled(&self, jid: &BareJid) -> bool {
        let Some(omemo) = self.omemo() else {
            return false;
        };
        if let Some(room) = self.rooms.get(jid)
            && !room.private
        {
            // Turned on in a room that later turned out not to be private:
            // sending fails, rather than going out in plain text.
            return omemo.encryption(jid.as_str()) == Some(true);
        }
        omemo.encryption(jid.as_str()).unwrap_or_else(|| {
            self.encryption_targets(jid).iter().any(|target| {
                omemo
                    .device_list(target.as_str())
                    .is_some_and(|l| !l.is_empty())
            })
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

    async fn fetch_device_list(&mut self, jid: &BareJid) -> Result<()> {
        self.e2e.fetched_lists.insert(jid.clone());
        let pushes = self.e2e.pushed_lists.get(jid).copied().unwrap_or(0);
        let id = self.next_id("omemo-list");
        let iq = Iq::Get {
            from: None,
            to: (*jid != self.own).then(|| Jid::from(jid.clone())),
            id: id.clone(),
            payload: items_request(oxml::DEVICE_LIST_NODE),
        };
        self.send_iq(id, iq, OmemoIq::DeviceList(jid.clone(), pushes))
            .await
    }

    async fn fetch_bundle(&mut self, jid: &BareJid, device: u32) -> Result<()> {
        self.e2e.fetched_bundles.insert((jid.clone(), device));
        let id = self.next_id("omemo-bundle");
        let iq = Iq::Get {
            from: None,
            to: (*jid != self.own).then(|| Jid::from(jid.clone())),
            id: id.clone(),
            payload: items_request(&oxml::bundle_node(device)),
        };
        self.send_iq(id, iq, OmemoIq::Bundle(jid.clone(), device))
            .await
    }

    async fn publish(&mut self, node: String, item: Element, with_options: bool) -> Result<()> {
        log::debug!("{}: publishing {node}", self.own);
        let id = self.next_id("omemo-publish");
        let iq = Iq::Set {
            from: None,
            to: None,
            id: id.clone(),
            payload: publish_request(&node, item.clone(), with_options),
        };
        self.send_iq(
            id,
            iq,
            OmemoIq::Publish {
                node,
                item,
                with_options,
            },
        )
        .await
    }

    pub(crate) async fn publish_bundle(&mut self) -> Result<()> {
        let Some(omemo) = self.e2e.omemo.as_mut() else {
            return Ok(());
        };
        let node = oxml::bundle_node(omemo.device_id());
        let item = oxml::bundle_element(&omemo.bundle());
        self.publish(node, item, true).await
    }

    /// Fetches what encrypting for `jid` still needs: the device list, then
    /// the bundles of devices without a session.
    async fn prepare_keys(&mut self, jid: &BareJid) -> Result<()> {
        if !self.e2e.fetched_lists.contains(jid) {
            return self.fetch_device_list(jid).await;
        }
        let missing: Vec<u32> = self
            .omemo()
            .map(|o| o.devices_without_session(jid.as_str()))
            .unwrap_or_default()
            .into_iter()
            .filter(|d| !self.e2e.fetched_bundles.contains(&(jid.clone(), *d)))
            .collect();
        for device in missing {
            self.fetch_bundle(jid, device).await?;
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
        if self.omemo().is_none() || self.rooms.get(jid).is_some_and(|r| !r.private) {
            return Ok(());
        }
        self.notify_security(jid);
        let group = self.rooms.contains_key(jid);
        for target in self.encryption_targets(jid) {
            let has_devices = self
                .omemo()
                .and_then(|o| o.device_list(target.as_str()))
                .is_some_and(|l| !l.is_empty());
            let asking = self.e2e.iqs.values().any(|iq| iq.waits_for(&target));
            if group && !has_devices && !asking {
                // Members who are not contacts push no device lists to us:
                // ask again.
                self.fetch_device_list(&target).await?;
            } else if self.encryption_enabled(jid) || !self.e2e.fetched_lists.contains(&target) {
                self.prepare_keys(&target).await?;
            }
        }
        let own = self.own.clone();
        self.prepare_keys(&own).await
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
                .is_some_and(|o| o.device_list(target.as_str()).is_none_or(|l| l.is_empty()));
            if no_devices && !self.e2e.iqs.values().any(|iq| iq.waits_for(&target)) {
                self.fetch_device_list(&target).await?;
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
            ..
        } = send;
        let own = self.own.clone();
        let group = self.rooms.contains_key(&to);
        let targets = self.encryption_targets(&to);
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
                .any(|(jid, _)| targets.iter().any(|t| t.as_str() == jid))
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
            let encrypted = omemo.encrypt(&recipients, Some(&body))?;
            if let Some(key) = cache_key(&encrypted) {
                omemo.remember(key, body.clone());
            }
            anyhow::Ok(encrypted)
        })();
        let encrypted = match encrypted {
            Ok(e) => e,
            Err(e) => {
                self.show_state(&to, &id, MessageState::Failed);
                self.ctx.events.error(format!("{e:#}"));
                return;
            }
        };
        stanza.payloads.push(oxml::encrypted_element(&encrypted));
        stanza.payloads.push(hint("store"));
        stanza.payloads.push(
            Element::builder("encryption", ns::EME)
                .attr(xml_ncname!("namespace").into(), oxml::NS)
                .attr(xml_ncname!("name").into(), "OMEMO")
                .build(),
        );
        stanza
            .bodies
            .insert(Lang(String::new()), oxml::FALLBACK_BODY.to_owned());
        let state = match self.send(stanza.into()).await {
            Ok(()) => {
                self.pending.insert(id.clone(), to.clone());
                // Group messages stay "sending" until the room reflects them.
                if group {
                    return;
                }
                MessageState::Sent
            }
            Err(_) => MessageState::Failed,
        };
        self.show_state(&to, &id, state);
    }

    /// Handles the answer to an OMEMO IQ.
    pub(crate) async fn on_omemo_iq(
        &mut self,
        kind: OmemoIq,
        result: Result<Option<Element>, StanzaError>,
    ) -> Result<()> {
        log::debug!("{}: OMEMO IQ answered: {}", self.own, kind.describe());
        match kind {
            OmemoIq::DeviceList(jid, pushes) => {
                if self.e2e.pushed_lists.get(&jid).copied().unwrap_or(0) != pushes {
                    // A push since the fetch was sent is newer than its answer.
                    log::debug!("dropping a stale OMEMO device list of {jid}");
                    return self.pump_queue().await;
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
                    Some(list) => self.on_device_list(jid, list).await?,
                    None => {
                        let why = match &result {
                            Err(e) => error_text(e),
                            Ok(_) => "malformed list".to_owned(),
                        };
                        log::warn!("OMEMO device list of {jid}: {why}");
                        self.pump_queue().await?;
                    }
                }
            }
            OmemoIq::Bundle(jid, device) => {
                let bundle = match &result {
                    Ok(Some(pubsub)) => pubsub
                        .get_child("items", ns::PUBSUB)
                        .and_then(|items| first_item(items, ns::PUBSUB))
                        .ok_or_else(|| anyhow!("empty bundle"))
                        .and_then(|b| Ok(oxml::parse_bundle(b)?)),
                    Ok(None) => Err(anyhow!("empty bundle")),
                    Err(e) => Err(anyhow!("{}", error_text(e))),
                };
                match bundle {
                    Ok(bundle) => {
                        if let Some(omemo) = self.e2e.omemo.as_mut()
                            && let Err(e) = omemo.build_session(jid.as_str(), device, &bundle)
                        {
                            log::warn!("OMEMO session with {jid}/{device}: {e}");
                        }
                        self.security_changed(&jid);
                    }
                    Err(e) => log::info!("no OMEMO bundle for {jid}/{device}: {e:#}"),
                }
                self.pump_queue().await?;
            }
            OmemoIq::Publish {
                node,
                item,
                with_options,
            } => match result {
                Ok(_) => {
                    if node.starts_with("eu.siacs.conversations.axolotl.bundles:") {
                        self.e2e.bundle_published = true;
                        if let Some(omemo) = self.e2e.omemo.as_mut() {
                            omemo.bundle_published()?;
                        }
                    }
                }
                // Servers without publish options (or with a node set up
                // otherwise) refuse them; publish without.
                Err(e) if with_options => {
                    log::info!("publishing {node} with options failed: {}", error_text(&e));
                    self.publish(node, item, false).await?;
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
    async fn on_device_list(&mut self, jid: BareJid, list: Vec<u32>) -> Result<()> {
        log::debug!("{}: device list of {jid}: {list:?}", self.own);
        let Some(omemo) = self.e2e.omemo.as_mut() else {
            return Ok(());
        };
        omemo.set_device_list(jid.as_str(), list.clone())?;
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
                    oxml::DEVICE_LIST_NODE.to_owned(),
                    oxml::device_list_element(ids),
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
        let waiting = jid == self.own
            || self
                .e2e
                .queue
                .iter()
                .any(|q| self.encryption_targets(&q.to).contains(&jid));
        if waiting {
            self.prepare_keys(&jid).await?;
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
        if let Some(items) = event
            .get_child("items", ns::PUBSUB_EVENT)
            .filter(|items| items.attr("node") == Some(oxml::DEVICE_LIST_NODE))
        {
            // An event without an item retracted the list; a malformed one
            // is ignored.
            let list = match first_item(items, ns::PUBSUB_EVENT) {
                Some(list) => oxml::parse_device_list(list).ok(),
                None => Some(Vec::new()),
            };
            if let Some(list) = list {
                self.e2e.fetched_lists.insert(from.clone());
                *self.e2e.pushed_lists.entry(from.clone()).or_default() += 1;
                self.on_device_list(from, list).await?;
            } else {
                log::warn!("ignoring a malformed OMEMO device list from {from}");
            }
        }
        Ok(true)
    }

    /// Decrypts an OMEMO message in place: the body becomes the plaintext,
    /// or a note on why it cannot be read. `sender` is the real address of
    /// who sent it, unknown for room occupants whose address is hidden.
    pub(crate) async fn decrypt_incoming(
        &mut self,
        message: &mut XmppMessage,
        sender: Option<&BareJid>,
    ) -> Incoming {
        let Some(index) = message
            .payloads
            .iter()
            .position(|p| p.is("encrypted", oxml::NS))
        else {
            return Incoming::Plain;
        };
        let element = message.payloads.remove(index);
        let set_body = |message: &mut XmppMessage, body: String| {
            message.bodies.clear();
            message.bodies.insert(Lang(String::new()), body);
        };
        let encrypted = match oxml::parse_encrypted(&element) {
            Ok(e) => e,
            Err(e) => {
                set_body(
                    message,
                    format!("Could not read this encrypted message: {e}"),
                );
                return Incoming::Failed;
            }
        };
        let Some(omemo) = self.e2e.omemo.as_mut() else {
            set_body(
                message,
                "Encrypted with OMEMO, which is unavailable on this device.".into(),
            );
            return Incoming::Failed;
        };
        let key = cache_key(&encrypted);
        if let Some(body) = key.as_deref().and_then(|k| omemo.cached(k)) {
            let body = body.to_owned();
            set_body(message, body);
            return Incoming::Decrypted;
        }
        let Some(sender) = sender else {
            set_body(
                message,
                "Could not tell who sent this encrypted message, so it cannot be decrypted.".into(),
            );
            return Incoming::Failed;
        };
        let own_device = omemo.device_id();
        match omemo.decrypt(sender.as_str(), &encrypted) {
            Ok(decrypted) => {
                if decrypted.republish
                    && let Err(e) = self.publish_bundle().await
                {
                    log::warn!("republishing the OMEMO bundle: {e:#}");
                }
                self.notify_security(sender);
                match decrypted.body {
                    Some(body) => {
                        if let (Some(key), Some(omemo)) = (key, self.e2e.omemo.as_mut()) {
                            omemo.remember(key, body.clone());
                        }
                        set_body(message, body);
                        Incoming::Decrypted
                    }
                    None => Incoming::KeysOnly,
                }
            }
            Err(_) if encrypted.payload.is_none() => Incoming::KeysOnly,
            Err(conflux_omemo::Error::NotForThisDevice)
                if *sender == self.own && encrypted.sid == own_device =>
            {
                set_body(
                    message,
                    "Sent encrypted from this device before its text was kept.".into(),
                );
                Incoming::Failed
            }
            Err(conflux_omemo::Error::NotForThisDevice) => {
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

    /// Writes the cache of decrypted bodies if it changed.
    pub(crate) fn save_omemo_history(&mut self) {
        if let Some(omemo) = self.e2e.omemo.as_mut()
            && let Err(e) = omemo.save_history()
        {
            log::warn!("saving OMEMO history: {e}");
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
                .send(BackendEvent::ConversationUpserted(conversation));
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
            available: targets.iter().any(|target| {
                omemo
                    .device_list(target.as_str())
                    .is_some_and(|l| !l.is_empty())
            }),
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
            self.ctx.events.send(BackendEvent::Security(security));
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
            oxml::device_list_element([1]),
            true,
        ));
        assert!(xml.contains("pubsub#access_model"));
        assert!(xml.contains("<value>open</value>"));
        assert!(xml.contains("id=\"current\"") || xml.contains("id='current'"));
        let plain = String::from(&publish_request("n", oxml::device_list_element([1]), false));
        assert!(!plain.contains("publish-options"));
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
