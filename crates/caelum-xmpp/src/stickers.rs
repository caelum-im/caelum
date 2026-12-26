// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Stickers (XEP-0449): pictures shown on their own, sent from the packs
//! the account publishes, which others may add to theirs.
//!
//! A sticker is a shared file (XEP-0447) marked as one, with a description
//! as the body for clients that do not show it. A pack is a PEP item that
//! describes its files and where they are; its id comes from its content,
//! so a changed pack is a new one, which replaces the one before. The
//! pictures a user adds are uploaded like any other file. PEP keeps no order
//! that a client can choose, so that of the packs is kept on this device.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context as _, Result, anyhow, bail};
use base64::Engine as _;
use base64::prelude::BASE64_STANDARD;
use caelum_core::media::LocalFile;
use caelum_core::{
    Attachment, AttachmentKind, ConversationId, ImagePack, MediaEvent, Message, MessageState,
    PackChange, PackImage,
};
use tokio_xmpp::jid::{BareJid, Jid};
use tokio_xmpp::minidom::Element;
use tokio_xmpp::minidom::rxml::xml_ncname;
use tokio_xmpp::parsers::hashes::{Algo, Hash};
use tokio_xmpp::parsers::http_upload::{SlotRequest, SlotResult};
use tokio_xmpp::parsers::iq::Iq;
use tokio_xmpp::parsers::ns;
use tokio_xmpp::parsers::stanza_error::{DefinedCondition, StanzaError};

use crate::parse::{Action, Parsed};
use crate::sharing::{self, Received, Remote, Share};
use crate::{Internal, Session, now_ms};

pub const NS_STICKERS: &str = "urn:xmpp:stickers:0";
/// The largest picture to load or add as a sticker.
const MAX_SIZE: u64 = 4 * 1024 * 1024;

/// A pack a sticker says it is from.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct PackRef {
    pub id: String,
    /// Who publishes it, `None` for the sender.
    #[serde(default, with = "crate::serial::jid")]
    jid: Option<BareJid>,
    node: Option<String>,
}

#[derive(Clone, Debug)]
struct Pack {
    id: String,
    name: String,
    stickers: Vec<Sticker>,
    /// As it was published, for passing it on unchanged.
    element: Element,
}

#[derive(Clone, Debug)]
struct Sticker {
    /// What it is picked by; no two of a pack have the same.
    shortcode: String,
    /// What stands in for the picture: often an emoji.
    text: String,
    remote: Remote,
    attachment: Attachment,
    /// The `<file/>` and `<sources/>` of the pack, which a message repeats.
    file: Element,
    sources: Element,
}

pub enum StickerIq {
    /// The packs of the account.
    List,
    /// A pack someone else publishes.
    Fetch(String),
    Publish {
        pack: Element,
        id: String,
        with_options: bool,
        /// The pack it is a newer version of.
        replaces: Option<String>,
    },
    Remove(String),
}

/// Where pictures go once they are uploaded.
#[derive(Debug)]
enum Destination {
    /// A new pack of this name.
    New(String),
    /// The pack with this id.
    Pack(String),
}

/// Pictures on their way into a pack.
struct Adding {
    into: Destination,
    /// Not uploaded yet.
    waiting: usize,
    uploaded: Vec<Share>,
}

/// Something the user asked to do to their packs.
#[derive(Debug)]
enum Edit {
    Create(String, Vec<PathBuf>),
    Change(String, PackChange),
}

#[derive(Default)]
pub struct StickerSession {
    /// The account's packs, once known.
    packs: Option<Vec<Pack>>,
    /// The conversations whose packs the UI asked for.
    listed: HashSet<ConversationId>,
    pub iqs: HashMap<String, StickerIq>,
    /// Changes waiting for the one before them, or for the packs to be
    /// known: each starts from what the last one left.
    edits: VecDeque<Edit>,
    /// The ids packs have now, by those they had before they were changed.
    replaced: HashMap<String, String>,
    /// The packs in the order the user put them, by id.
    order: Vec<String>,
    /// Pictures waiting for their upload slot.
    pub slots: HashMap<String, LocalFile>,
    adding: Option<Adding>,
}

impl StickerSession {
    /// Forgets what was asked on a stream that is gone: no answer comes.
    pub fn stream_started(&mut self) {
        self.iqs.clear();
        let lost = self.slots.len();
        self.slots.clear();
        if let Some(adding) = &mut self.adding {
            adding.waiting = adding.waiting.saturating_sub(lost);
            if adding.waiting == 0 {
                self.adding = None;
            }
        }
        if self.adding.is_none() {
            self.edits.clear();
        }
    }

    /// A change is on its way to the server.
    fn busy(&self) -> bool {
        self.adding.is_some()
            || self
                .iqs
                .values()
                .any(|iq| matches!(iq, StickerIq::Publish { .. } | StickerIq::Remove(_)))
    }

    /// The id now of the pack that had this one.
    fn current(&self, id: &str) -> String {
        let mut id = id;
        // As many steps as there are changes: a change taken back leads
        // round in a circle.
        for _ in 0..self.replaced.len() {
            match self.replaced.get(id) {
                Some(next) => id = next,
                None => break,
            }
        }
        id.to_owned()
    }

    /// Puts the packs in the user's order, those it does not name last.
    fn sort(&mut self) {
        let order = &self.order;
        if let Some(packs) = &mut self.packs {
            packs.sort_by_key(|pack| {
                order
                    .iter()
                    .position(|id| *id == pack.id)
                    .unwrap_or(usize::MAX)
            });
        }
    }
}

/// Makes the file a message shares a sticker, if the message says so.
/// Returns the pack it is from, if that can be looked up.
pub fn received(payloads: &[Element], file: &mut Received) -> Option<PackRef> {
    let sticker = payloads.iter().find(|p| p.is("sticker", NS_STICKERS))?;
    if file.attachment.kind != AttachmentKind::Image {
        return None;
    }
    // The body stands in for the picture, and says what it shows.
    let body = std::mem::take(&mut file.caption);
    let text = payloads
        .iter()
        .find(|p| p.is("file-sharing", sharing::NS_SHARING))
        .and_then(|p| p.get_child("file", sharing::NS_METADATA))
        .and_then(description)
        .or_else(|| Some(body.trim().to_owned()).filter(|b| !b.is_empty()));
    if let Some(text) = text {
        file.attachment.name = text;
    }
    file.attachment.sticker = true;
    let pack = PackRef {
        id: sticker.attr("pack")?.to_owned(),
        jid: sticker.attr("jid").and_then(|jid| BareJid::new(jid).ok()),
        node: sticker.attr("node").map(str::to_owned),
    };
    file.attachment.sticker_pack = Some(pack.id.clone());
    Some(pack)
}

/// What a file's metadata says it shows, in no language in particular if
/// there is one such.
fn description(file: &Element) -> Option<String> {
    let texts = || {
        file.children()
            .filter(|c| c.is("desc", sharing::NS_METADATA))
    };
    texts()
        .find(|d| lang(d).is_none())
        .or_else(|| texts().next())
        .map(|d| d.text().trim().to_owned())
        .filter(|text| !text.is_empty())
}

fn lang(element: &Element) -> Option<&str> {
    element
        .attrs()
        .iter()
        .find(|((_, name), _)| name.as_str() == "lang")
        .map(|(_, value)| value.as_str())
}

impl Pack {
    /// Reads the pack published as the item `id`, with the stickers whose
    /// pictures can be loaded.
    fn read(id: &str, element: &Element) -> Option<Self> {
        if !element.is("pack", NS_STICKERS) {
            return None;
        }
        let mut stickers: Vec<Sticker> = Vec::new();
        for item in element.children().filter(|c| c.is("item", NS_STICKERS)) {
            let Some(mut sticker) = Sticker::read(item) else {
                continue;
            };
            let base = sticker.shortcode.clone();
            let mut n = 1;
            while stickers.iter().any(|s| s.shortcode == sticker.shortcode) {
                n += 1;
                sticker.shortcode = format!("{base}-{n}");
            }
            stickers.push(sticker);
        }
        let names = || element.children().filter(|c| c.is("name", NS_STICKERS));
        let name = names()
            .find(|n| lang(n).is_none())
            .or_else(|| names().next())
            .map(|n| n.text().trim().to_owned())
            .filter(|name| !name.is_empty());
        Some(Self {
            id: id.to_owned(),
            name: name.unwrap_or_else(|| "Stickers".to_owned()),
            stickers,
            element: element.clone(),
        })
    }

    /// Its maker does not let others add it.
    fn restricted(&self) -> bool {
        self.element.has_child("restricted", NS_STICKERS)
    }

    /// As the UI shows it.
    fn image_pack(&self) -> ImagePack {
        ImagePack {
            id: self.id.clone(),
            name: self.name.clone(),
            avatar: None,
            images: self
                .stickers
                .iter()
                .map(|s| PackImage {
                    shortcode: s.shortcode.clone(),
                    body: s.text.clone(),
                    key: s.key(),
                    emoticon: false,
                    sticker: true,
                })
                .collect(),
            can_edit: true,
            everywhere: None,
        }
    }
}

impl Sticker {
    fn read(item: &Element) -> Option<Self> {
        let file = item.get_child("file", sharing::NS_METADATA)?;
        let sources = item.get_child("sources", sharing::NS_SHARING)?;
        let shared = sharing::received(&[sharing_element(file, sources)], "")?;
        if shared.attachment.kind != AttachmentKind::Image {
            return None;
        }
        // The hash tells one from another, and every pack has it.
        shared.remote.as_ref()?.hash.as_ref()?;
        let text = description(file).unwrap_or_else(|| shared.attachment.name.clone());
        Some(Self {
            shortcode: text.trim_matches(':').to_owned(),
            remote: shared.remote?,
            attachment: Attachment {
                name: text.clone(),
                sticker: true,
                ..shared.attachment
            },
            text,
            file: file.clone(),
            sources: sources.clone(),
        })
    }

    /// Names its picture, by its hash.
    fn key(&self) -> String {
        let hash = self.remote.hash.as_ref();
        let hex: String = hash
            .iter()
            .flat_map(|h| h.hash.iter().take(32))
            .map(|b| format!("{b:02x}"))
            .collect();
        format!("sticker-{hex}")
    }
}

fn sharing_element(file: &Element, sources: &Element) -> Element {
    Element::builder("file-sharing", sharing::NS_SHARING)
        .attr(xml_ncname!("disposition").into(), "inline")
        .append(file.clone())
        .append(sources.clone())
        .build()
}

/// The hash of a pack (§3.3.2), over its names and what is in it.
fn pack_hash(pack: &Element) -> Option<Hash> {
    let mut texts: Vec<String> = pack
        .children()
        .filter(|c| c.is("name", NS_STICKERS) || c.is("summary", NS_STICKERS))
        .map(|c| {
            format!(
                "{}\x1f{}\x1f{}\x1f\x1e",
                c.name(),
                lang(c).unwrap_or_default(),
                c.text()
            )
        })
        .collect();
    texts.sort();
    let mut items: Vec<String> = pack
        .children()
        .filter(|c| c.is("item", NS_STICKERS))
        .filter_map(|item| {
            let file = item.get_child("file", sharing::NS_METADATA)?;
            let mut hashes: Vec<String> = file
                .children()
                .filter(|c| c.is("hash", ns::HASHES))
                .map(|h| {
                    let algo = h.attr("algo").unwrap_or_default();
                    format!("{algo}\x1f{}\x1f\x1e", h.text())
                })
                .collect();
            hashes.sort();
            let text = description(file).unwrap_or_default();
            Some(format!("{text}\x1e{}\x1d", hashes.concat()))
        })
        .collect();
    items.sort();
    let data = format!("{}\x1c{}\x1c", texts.concat(), items.concat());
    sharing::hash(data.as_bytes(), &Algo::Sha_256)
}

/// A pack of these `<item/>`s, and its id.
fn make_pack(name: &str, items: Vec<Element>) -> Option<(String, Element)> {
    let mut pack = Element::builder("pack", NS_STICKERS)
        .append(Element::builder("name", NS_STICKERS).append(name).build())
        // The specification asks for one.
        .append(Element::builder("summary", NS_STICKERS).append("").build())
        .append_all(items)
        .build();
    let id = seal(&mut pack)?;
    Some((id, pack))
}

/// Gives a pack the hash of what is in it now, and returns its id, which
/// comes from that.
fn seal(pack: &mut Element) -> Option<String> {
    while pack.remove_child("hash", ns::HASHES).is_some() {}
    let hash = pack_hash(pack)?;
    let id = BASE64_STANDARD.encode(&hash.hash[..18]);
    pack.append_child(hash.into());
    Some(id)
}

/// `pack` with its children as `change` leaves them.
fn rebuilt(pack: &Element, change: impl FnOnce(&mut Vec<Element>)) -> Option<(String, Element)> {
    let mut children: Vec<Element> = pack.children().cloned().collect();
    change(&mut children);
    let mut pack = Element::builder("pack", NS_STICKERS)
        .append_all(children)
        .build();
    let id = seal(&mut pack)?;
    Some((id, pack))
}

/// The hash that tells the picture of an `<item/>` from others.
fn picture_hash(item: &Element) -> Option<String> {
    item.get_child("file", sharing::NS_METADATA)?
        .get_child("hash", ns::HASHES)
        .map(Element::text)
}

/// `pack` under another name, in no language in particular.
fn renamed(pack: &Element, name: &str) -> Option<(String, Element)> {
    rebuilt(pack, |children| {
        children.retain(|c| !c.is("name", NS_STICKERS));
        let name = Element::builder("name", NS_STICKERS).append(name).build();
        children.insert(0, name);
    })
}

/// `pack` with these `<item/>`s after its own, but for those with the same
/// pictures.
fn with_items(pack: &Element, items: Vec<Element>) -> Option<(String, Element)> {
    rebuilt(pack, |children| {
        for item in items {
            children.retain(|known| {
                !known.is("item", NS_STICKERS) || picture_hash(known) != picture_hash(&item)
            });
            children.push(item);
        }
    })
}

/// `pack` without one of its stickers.
fn without(pack: &Pack, sticker: &Sticker) -> Option<(String, Element)> {
    rebuilt(&pack.element, |children| {
        children.retain(|c| c.get_child("file", sharing::NS_METADATA) != Some(&sticker.file))
    })
}

/// `pack` with one of its stickers standing for another text.
fn redescribed(pack: &Pack, sticker: &Sticker, text: &str) -> Option<(String, Element)> {
    rebuilt(&pack.element, |children| {
        for item in children {
            let Some(file) = item
                .children_mut()
                .find(|c| c.is("file", sharing::NS_METADATA) && **c == sticker.file)
            else {
                continue;
            };
            while file.remove_child("desc", sharing::NS_METADATA).is_some() {}
            file.append_child(
                Element::builder("desc", sharing::NS_METADATA)
                    .append(text)
                    .build(),
            );
        }
    })
}

/// What the user called a pack.
fn pack_name(name: &str) -> Result<String> {
    match name.trim() {
        "" => bail!("a sticker pack needs a name"),
        name => Ok(name.to_owned()),
    }
}

/// What a sticker made from a file shows, going by the file's name.
fn text_for(name: &str) -> String {
    let stem = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
    let text = stem.replace(['_', ':'], " ");
    match text.trim() {
        "" => "sticker".to_owned(),
        text => text.to_owned(),
    }
}

impl Session {
    /// Answers `ListImagePacks`: with the packs known, and again if the
    /// account has others by now.
    pub(crate) async fn list_stickers(&mut self, conversation: ConversationId) -> Result<()> {
        self.stickers.listed.insert(conversation.clone());
        if let Some(packs) = &self.stickers.packs {
            self.ctx.events.send(MediaEvent::ImagePacks {
                conversation,
                packs: packs.iter().map(Pack::image_pack).collect(),
                can_create: true,
            });
        }
        self.request_stickers().await
    }

    async fn request_stickers(&mut self) -> Result<()> {
        let asked = |iq: &StickerIq| matches!(iq, StickerIq::List);
        if self.stickers.iqs.values().any(asked) {
            return Ok(());
        }
        self.request_packs(None, NS_STICKERS, None, StickerIq::List)
            .await
    }

    /// Asks for a pack, or all of them, of a node.
    async fn request_packs(
        &mut self,
        from: Option<BareJid>,
        node: &str,
        id: Option<&str>,
        kind: StickerIq,
    ) -> Result<()> {
        let mut items =
            Element::builder("items", ns::PUBSUB).attr(xml_ncname!("node").into(), node);
        if let Some(id) = id {
            items = items.append(
                Element::builder("item", ns::PUBSUB)
                    .attr(xml_ncname!("id").into(), id)
                    .build(),
            );
        }
        let iq = Iq::Get {
            from: None,
            to: from.map(Jid::from),
            id: self.next_id("stickers"),
            payload: Element::builder("pubsub", ns::PUBSUB)
                .append(items.build())
                .build(),
        };
        self.send_sticker_iq(iq, kind).await
    }

    async fn send_sticker_iq(&mut self, iq: Iq, kind: StickerIq) -> Result<()> {
        let (Iq::Get { id, .. } | Iq::Set { id, .. }) = &iq else {
            return Ok(());
        };
        let id = id.clone();
        self.stickers.iqs.insert(id.clone(), kind);
        if let Err(e) = self.send(iq.into()).await {
            self.stickers.iqs.remove(&id);
            return Err(e);
        }
        Ok(())
    }

    /// The account's packs changed: tells every conversation that shows
    /// them.
    fn stickers_changed(&self) {
        let packs: Vec<ImagePack> = self
            .stickers
            .packs
            .iter()
            .flatten()
            .map(Pack::image_pack)
            .collect();
        for conversation in &self.stickers.listed {
            self.ctx.events.send(MediaEvent::ImagePacks {
                conversation: conversation.clone(),
                packs: packs.clone(),
                can_create: true,
            });
        }
    }

    pub(crate) async fn on_sticker_iq(
        &mut self,
        kind: StickerIq,
        result: Result<Option<Element>, StanzaError>,
    ) -> Result<()> {
        match kind {
            StickerIq::List => {
                let packs = match result {
                    Ok(payload) => read_packs(payload.as_ref()),
                    // None published yet.
                    Err(e) if e.defined_condition == DefinedCondition::ItemNotFound => Vec::new(),
                    Err(e) => {
                        log::info!("the account's stickers: {}", crate::reason(&e));
                        if self.stickers.packs.is_some() {
                            return Ok(());
                        }
                        Vec::new()
                    }
                };
                self.stickers.packs = Some(packs);
                self.stickers.sort();
                self.stickers_changed();
                self.next_pack_edit().await;
            }
            StickerIq::Fetch(id) => {
                let payload = result.map_err(|e| {
                    anyhow!(
                        "the sticker pack could not be loaded: {}",
                        crate::reason(&e)
                    )
                })?;
                let pack = read_packs(payload.as_ref())
                    .into_iter()
                    .find(|pack| pack.id == id)
                    .ok_or_else(|| anyhow!("that sticker pack is no longer there"))?;
                if pack.restricted() {
                    bail!("the maker of “{}” does not let others add it", pack.name);
                }
                self.publish_pack(pack.element, id, true, None).await?;
            }
            StickerIq::Publish {
                pack,
                id,
                with_options,
                replaces,
            } => match result {
                Ok(_) => {
                    let packs = self.stickers.packs.get_or_insert_default();
                    let replaces = replaces.filter(|old| *old != id);
                    let old = packs
                        .iter()
                        .position(|p| p.id == id || Some(&p.id) == replaces.as_ref());
                    if let Some(pack) = Pack::read(&id, &pack) {
                        match old {
                            Some(ix) => packs[ix] = pack,
                            None => packs.push(pack),
                        }
                    }
                    if let Some(old) = &replaces {
                        self.stickers.replaced.remove(&id);
                        self.stickers.replaced.insert(old.clone(), id.clone());
                        self.ctx.events.send(MediaEvent::PackReplaced {
                            from: old.clone(),
                            to: id,
                        });
                    }
                    self.save_pack_order();
                    self.stickers_changed();
                    if let Some(old) = replaces {
                        self.remove_sticker_pack(old).await?;
                    }
                    self.next_pack_edit().await;
                }
                // As for OMEMO: not every server knows the options, and a
                // node may be set up otherwise.
                Err(_) if with_options => self.publish_pack(pack, id, false, replaces).await?,
                Err(e) => {
                    self.pack_failed(format!(
                        "the sticker pack could not be saved: {}",
                        crate::reason(&e)
                    ));
                    self.next_pack_edit().await;
                }
            },
            StickerIq::Remove(id) => {
                match result {
                    Err(e) if e.defined_condition != DefinedCondition::ItemNotFound => self
                        .pack_failed(format!(
                            "the sticker pack could not be removed: {}",
                            crate::reason(&e)
                        )),
                    _ => {
                        self.stickers
                            .packs
                            .get_or_insert_default()
                            .retain(|pack| pack.id != id);
                        self.save_pack_order();
                        self.stickers_changed();
                    }
                }
                self.next_pack_edit().await;
            }
        }
        Ok(())
    }

    async fn publish_pack(
        &mut self,
        pack: Element,
        id: String,
        with_options: bool,
        replaces: Option<String>,
    ) -> Result<()> {
        let request = crate::omemo::publish_request(NS_STICKERS, &id, pack.clone(), with_options);
        let iq = crate::iq_set(self.next_id("stickers"), None, request);
        let kind = StickerIq::Publish {
            pack,
            id,
            with_options,
            replaces,
        };
        self.send_sticker_iq(iq, kind).await
    }

    /// Takes a pack out of the account.
    async fn remove_sticker_pack(&mut self, id: String) -> Result<()> {
        let request = Element::builder("pubsub", ns::PUBSUB)
            .append(
                Element::builder("retract", ns::PUBSUB)
                    .attr(xml_ncname!("node").into(), NS_STICKERS)
                    .attr(xml_ncname!("notify").into(), "true")
                    .append(
                        Element::builder("item", ns::PUBSUB)
                            .attr(xml_ncname!("id").into(), id.as_str())
                            .build(),
                    )
                    .build(),
            )
            .build();
        let iq = crate::iq_set(self.next_id("stickers"), None, request);
        self.send_sticker_iq(iq, StickerIq::Remove(id)).await
    }

    /// Adds the pack that the sticker `message_id` is from to the
    /// account's.
    pub(crate) async fn add_sticker_pack(
        &mut self,
        conversation: BareJid,
        message_id: &str,
    ) -> Result<()> {
        let pack = self
            .timelines
            .sticker_pack(&conversation, message_id)
            .ok_or_else(|| anyhow!("that sticker names no pack"))?;
        let jid = match pack.jid {
            Some(jid) => jid,
            None => {
                let message = self
                    .timelines
                    .get(&conversation, message_id)
                    .ok_or_else(|| anyhow!("that message is no longer loaded"))?;
                let nick = message.sender_id.split_once('/').map(|(_, nick)| nick);
                match nick {
                    Some(nick) if self.rooms.contains_key(&conversation) => {
                        self.occupant_jid(&conversation, nick)
                    }
                    _ => BareJid::new(&message.sender_id).ok(),
                }
                .ok_or_else(|| {
                    anyhow!("the room does not say whose sticker that is, so its pack is unknown")
                })?
            }
        };
        let node = pack.node.as_deref().unwrap_or(NS_STICKERS).to_owned();
        // Answered there once the account has it.
        self.stickers
            .listed
            .insert(ConversationId(conversation.to_string()));
        self.request_packs(
            Some(jid),
            &node,
            Some(&pack.id),
            StickerIq::Fetch(pack.id.clone()),
        )
        .await
    }

    fn order_path(&self) -> Option<PathBuf> {
        let dir = self.ctx.storage.account_dir(&self.ctx.account).ok()?;
        Some(dir.join("xmpp-sticker-order.json"))
    }

    pub(crate) fn load_pack_order(&mut self) {
        self.stickers.order = self
            .order_path()
            .and_then(|p| caelum_core::fs::read(p).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
    }

    /// Keeps the order the packs are in.
    fn save_pack_order(&mut self) {
        let packs = self.stickers.packs.iter().flatten();
        let order: Vec<String> = packs.map(|pack| pack.id.clone()).collect();
        if order == self.stickers.order {
            return;
        }
        if let Some(path) = self.order_path()
            && let Err(e) = serde_json::to_vec(&order)
                .map_err(anyhow::Error::from)
                .and_then(|b| caelum_core::fs::write(path, b).map_err(Into::into))
        {
            log::error!("saving the order of the sticker packs: {e:#}");
        }
        self.stickers.order = order;
    }

    fn pack_failed(&self, reason: String) {
        self.ctx.events.send(MediaEvent::PackFailed(reason));
    }

    /// Makes a pack of pictures, once they are uploaded.
    pub(crate) async fn create_pack(&mut self, name: String, pictures: Vec<PathBuf>) -> Result<()> {
        self.edit_packs(Edit::Create(name, pictures)).await
    }

    pub(crate) async fn change_pack(&mut self, id: String, change: PackChange) -> Result<()> {
        self.edit_packs(Edit::Change(id, change)).await
    }

    async fn edit_packs(&mut self, edit: Edit) -> Result<()> {
        self.stickers.edits.push_back(edit);
        if self.stickers.packs.is_none() {
            return self.request_stickers().await;
        }
        self.next_pack_edit().await;
        Ok(())
    }

    /// Does the changes that wait, up to one the server has to answer. New
    /// pictures need the server's upload service, which takes a moment to
    /// find after connecting.
    pub(crate) async fn next_pack_edit(&mut self) {
        while self.stickers.packs.is_some()
            && (self.upload.is_some() || !self.discovering())
            && !self.stickers.busy()
            && let Some(edit) = self.stickers.edits.pop_front()
        {
            if let Err(e) = self.edit_pack(edit).await {
                self.pack_failed(format!("{e:#}"));
            }
        }
    }

    async fn edit_pack(&mut self, edit: Edit) -> Result<()> {
        let (id, change) = match edit {
            Edit::Create(name, pictures) => {
                let name = pack_name(&name)?;
                return self.add_pictures(Destination::New(name), pictures).await;
            }
            Edit::Change(id, change) => (self.stickers.current(&id), change),
        };
        let packs = self.stickers.packs.get_or_insert_default();
        let at = packs
            .iter()
            .position(|pack| pack.id == id)
            .ok_or_else(|| anyhow!("that sticker pack is no longer there"))?;
        let pack = &packs[at];
        let sticker = |shortcode: &str| {
            pack.stickers
                .iter()
                .find(|s| s.shortcode == shortcode)
                .ok_or_else(|| anyhow!("that sticker is no longer in its pack"))
        };
        let changed = match change {
            PackChange::AddPictures(pictures) => {
                return self.add_pictures(Destination::Pack(id), pictures).await;
            }
            PackChange::Remove => return self.remove_sticker_pack(id).await,
            PackChange::RemovePicture(shortcode) => {
                let changed = without(pack, sticker(&shortcode)?);
                if pack.stickers.len() == 1 {
                    return self.remove_sticker_pack(id).await;
                }
                changed
            }
            PackChange::MoveUp => {
                if at > 0 {
                    packs.swap(at - 1, at);
                    self.save_pack_order();
                    self.stickers_changed();
                }
                return Ok(());
            }
            PackChange::Rename(name) => renamed(&pack.element, &pack_name(&name)?),
            PackChange::RenamePicture { shortcode, to } => {
                let to = to.trim().trim_matches(':');
                if to.is_empty() {
                    bail!("a sticker needs a name");
                }
                redescribed(pack, sticker(&shortcode)?, to)
            }
            // They are the account's.
            PackChange::UseEverywhere(_) => return Ok(()),
        };
        let (new, element) = changed.ok_or_else(|| anyhow!("the pack has no hash"))?;
        if new == id {
            return Ok(());
        }
        self.publish_pack(element, new, true, Some(id)).await
    }

    /// Uploads pictures, which then go into a pack together.
    async fn add_pictures(&mut self, into: Destination, paths: Vec<PathBuf>) -> Result<()> {
        let service = self
            .upload
            .clone()
            .ok_or_else(|| anyhow!("your server does not offer file upload (XEP-0363)"))?;
        let mut files = Vec::new();
        for path in paths {
            let file = LocalFile::read(&path)?;
            if file.kind != AttachmentKind::Image {
                bail!("{} is not a picture", file.name);
            }
            if file.size > MAX_SIZE.min(service.max_size.unwrap_or(MAX_SIZE)) {
                bail!("{} is too large for a sticker", file.name);
            }
            files.push(file);
        }
        if files.is_empty() {
            bail!("a sticker pack needs a picture");
        }
        let mut waiting = 0;
        for file in files {
            let request = SlotRequest {
                filename: file.name.clone(),
                size: file.size,
                content_type: Some(file.mime.clone()),
            };
            let id = self.next_id("sticker-slot");
            self.send(
                Iq::from_get(id.clone(), request)
                    .with_to(service.jid.clone())
                    .into(),
            )
            .await?;
            self.stickers.slots.insert(id, file);
            waiting += 1;
        }
        self.stickers.adding = Some(Adding {
            into,
            waiting,
            uploaded: Vec::new(),
        });
        Ok(())
    }

    /// The server gave a picture its upload slot, or did not.
    pub(crate) fn on_sticker_slot(
        &self,
        file: LocalFile,
        result: Result<Option<Element>, StanzaError>,
    ) {
        let slot = match result {
            Ok(payload) => payload
                .and_then(|p| SlotResult::try_from(p).ok())
                .ok_or_else(|| anyhow!("the server gave no upload address")),
            Err(e) => Err(anyhow!("{}", crate::reason(&e))),
        };
        let http = self.http.clone();
        let done = self.internal_tx.clone();
        caelum_core::rt::spawn(async move {
            let result = async {
                let slot = slot?;
                let headers: Vec<(&'static str, String)> = slot
                    .put
                    .headers
                    .iter()
                    .map(|h| (h.name.as_str(), h.value.clone()))
                    .collect();
                let bytes = caelum_core::fs::read(&file.path)?;
                let share = Share {
                    name: file.name.clone(),
                    mime: file.mime.clone(),
                    size: bytes.len() as u64,
                    hash: sharing::hash(&bytes, &Algo::Sha_256),
                    dimensions: file.dimensions,
                    duration_ms: None,
                    url: slot.get.url,
                    key: None,
                    thumbnail: None,
                };
                crate::media::upload(&http, &slot.put.url, &headers, bytes, &file.mime).await?;
                anyhow::Ok(share)
            };
            let result = result
                .await
                .with_context(|| format!("Could not upload {}", file.name));
            let _ = done.send(Internal::StickerUploaded(result.map(Box::new)));
        });
    }

    /// A picture for a pack is uploaded, or is not to be.
    pub(crate) async fn on_sticker_uploaded(&mut self, result: Result<Box<Share>>) {
        // The stream it was for may be gone.
        let Some(adding) = &mut self.stickers.adding else {
            return;
        };
        adding.waiting = adding.waiting.saturating_sub(1);
        let mut failed = None;
        match result {
            Ok(share) => adding.uploaded.push(*share),
            Err(e) => failed = Some(format!("{e:#}")),
        }
        let done = adding.waiting == 0;
        if let Some(reason) = failed {
            self.pack_failed(reason);
        }
        if !done {
            return;
        }
        if let Some(adding) = self.stickers.adding.take()
            && !adding.uploaded.is_empty()
            && let Err(e) = self.publish_uploaded(adding).await
        {
            self.pack_failed(format!("{e:#}"));
        }
        self.next_pack_edit().await;
    }

    async fn publish_uploaded(&mut self, adding: Adding) -> Result<()> {
        let items = adding
            .uploaded
            .iter()
            .map(|share| {
                let (file, sources) = share.described(&text_for(&share.name));
                Element::builder("item", NS_STICKERS)
                    .append(file)
                    .append(sources)
                    .build()
            })
            .collect();
        let (made, replaces) = match adding.into {
            Destination::New(name) => (make_pack(&name, items), None),
            Destination::Pack(id) => {
                let packs = self.stickers.packs.iter().flatten();
                let pack = packs
                    .into_iter()
                    .find(|pack| pack.id == id)
                    .ok_or_else(|| anyhow!("that sticker pack is no longer there"))?;
                (with_items(&pack.element, items), Some(id))
            }
        };
        let (id, pack) = made.ok_or_else(|| anyhow!("the pack has no hash"))?;
        self.publish_pack(pack, id, true, replaces).await
    }

    /// Answers `FetchImage`: a sticker's picture, from the disk or from
    /// where its pack says it is.
    pub(crate) fn fetch_sticker(&self, key: String) {
        let events = self.ctx.events.clone();
        let sticker = self
            .stickers
            .packs
            .iter()
            .flatten()
            .flat_map(|pack| &pack.stickers)
            .find(|sticker| sticker.key() == key);
        let Some(sticker) = sticker else {
            events.send(MediaEvent::Avatar {
                key,
                result: Err("not a sticker of this account".to_owned()),
            });
            return;
        };
        let remote = sticker.remote.clone();
        // The key is made of hexadecimal digits only.
        let cached = self
            .ctx
            .storage
            .account_dir(&self.ctx.account)
            .ok()
            .map(|dir| dir.join("stickers").join(&key));
        let http = self.http.clone();
        caelum_core::rt::spawn(async move {
            if let Some(Ok(bytes)) = cached.as_ref().map(caelum_core::fs::read) {
                events.send(MediaEvent::Avatar {
                    key,
                    result: Ok(Arc::new(bytes)),
                });
                return;
            }
            let result = crate::media::download(&http, &remote, Some(MAX_SIZE)).await;
            if let (Ok(bytes), Some(path)) = (&result, &cached) {
                let saved = path
                    .parent()
                    .map(caelum_core::fs::create_dir_all)
                    .transpose()
                    .and_then(|_| caelum_core::fs::write(path, bytes));
                if let Err(e) = saved {
                    log::warn!("caching a sticker: {e}");
                }
            }
            events.send(MediaEvent::Avatar {
                key,
                result: result.map(Arc::new).map_err(|e| format!("{e:#}")),
            });
        });
    }

    /// Sends the sticker `shortcode` of the account's pack `pack`.
    pub(crate) async fn send_sticker(
        &mut self,
        to: BareJid,
        pack: &str,
        shortcode: &str,
        thread: Option<String>,
    ) -> Result<()> {
        self.require_sendable(&to)?;
        let sticker = self
            .stickers
            .packs
            .iter()
            .flatten()
            .find(|p| p.id == pack)
            .and_then(|p| p.stickers.iter().find(|s| s.shortcode == shortcode))
            .cloned()
            .ok_or_else(|| anyhow!("that sticker is no longer in its pack"))?;
        let (id, mut stanza) = self.stanza_to(&to);
        stanza.payloads.push(
            Element::builder("sticker", NS_STICKERS)
                .attr(xml_ncname!("pack").into(), pack)
                .build(),
        );
        stanza
            .payloads
            .push(sharing_element(&sticker.file, &sticker.sources));

        let in_thread = thread.map(|root| self.in_thread(&to, &root)).transpose()?;
        let mut reply = None;
        if let Some(in_thread) = in_thread {
            stanza.thread = Some(in_thread.thread);
            if let Some(original) = in_thread.answers {
                let (element, answered) = self.reply_to(&to, &original)?;
                stanza.payloads.push(element);
                reply = Some(answered);
            }
        }

        let group = self.rooms.contains_key(&to);
        let encrypted = self.encryption_enabled(&to);
        let mut echo = Message::text(id.clone(), self.own_sender(&to), "", now_ms());
        echo.own = true;
        echo.state = MessageState::Sending;
        echo.encrypted = encrypted;
        echo.attachment = Some(Attachment {
            sticker_pack: Some(pack.to_owned()),
            ..sticker.attachment
        });
        if let Some(room) = self.rooms.get(&to) {
            echo.sender_name = room.nick.clone();
        }
        self.touch_conversation(&to, group, &echo, false, false);
        self.apply(Parsed {
            stanza_id: Some(id.clone()),
            media: Some(sticker.remote),
            reply,
            thread: stanza.thread.as_ref().map(|t| t.id.clone()),
            ..Parsed::own(to.clone(), group, echo, Action::New)
        });
        self.dispatch(to, id, stanza, sticker.text, encrypted, None)
            .await
    }
}

/// The packs in an answer to a request for items.
fn read_packs(payload: Option<&Element>) -> Vec<Pack> {
    payload
        .and_then(|p| p.get_child("items", ns::PUBSUB))
        .into_iter()
        .flat_map(|items| items.children())
        .filter(|item| item.is("item", ns::PUBSUB))
        .filter_map(|item| {
            let pack = item.get_child("pack", NS_STICKERS)?;
            Pack::read(item.attr("id")?, pack)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn share(name: &str, content: &[u8]) -> Share {
        Share {
            name: name.into(),
            mime: "image/png".into(),
            size: content.len() as u64,
            hash: sharing::hash(content, &Algo::Sha_256),
            dimensions: Some((64, 48)),
            duration_ms: None,
            url: format!("https://up.example.org/{name}"),
            key: None,
            thumbnail: None,
        }
    }

    fn item(name: &str, content: &[u8]) -> Element {
        let (file, sources) = share(name, content).described(&text_for(name));
        Element::builder("item", NS_STICKERS)
            .append(file)
            .append(sources)
            .build()
    }

    #[test]
    fn a_pack_reads_back_as_it_was_made() {
        let items = vec![item("cat_wave.png", b"1"), item("cat_wave.webp", b"2")];
        let (id, element) = make_pack("My stickers", items).unwrap();
        assert_eq!(id.len(), 24);
        let hash = element.get_child("hash", ns::HASHES).unwrap().text();
        assert!(hash.starts_with(&id), "{hash}");
        let pack = Pack::read(&id, &element).unwrap();
        assert!(!pack.restricted());
        let shown = pack.image_pack();
        assert_eq!(shown.name, "My stickers");
        let codes: Vec<&str> = shown.images.iter().map(|i| i.shortcode.as_str()).collect();
        assert_eq!(codes, ["cat wave", "cat wave-2"]);
        assert_ne!(shown.images[0].key, shown.images[1].key);
        assert_eq!(pack.stickers[0].attachment.dimensions, Some((64, 48)));
    }

    #[test]
    fn a_changed_pack_keeps_the_rest_and_gets_another_id() {
        let read = |(id, element): (String, Element)| Pack::read(&id, &element).unwrap();
        let codes = |pack: &Pack| -> Vec<String> {
            pack.stickers.iter().map(|s| s.shortcode.clone()).collect()
        };
        let items = vec![item("cat.png", b"1"), item("tea.png", b"2")];
        let pack = read(make_pack("Mine", items).unwrap());

        let other = read(renamed(&pack.element, "Yours").unwrap());
        assert_eq!(other.name, "Yours");
        assert_eq!(codes(&other), ["cat", "tea"]);
        assert_ne!(other.id, pack.id);
        // The id is of what is in it, however it came to that.
        let back = read(renamed(&other.element, "Mine").unwrap());
        assert_eq!(back.id, pack.id);

        let called = read(redescribed(&pack, &pack.stickers[1], "chai").unwrap());
        assert_eq!(codes(&called), ["cat", "chai"]);
        assert_eq!(called.stickers[1].key(), pack.stickers[1].key());

        let fewer = read(without(&pack, &pack.stickers[0]).unwrap());
        assert_eq!(codes(&fewer), ["tea"]);

        // The same picture again takes the place of the one before.
        let more = vec![item("mug.png", b"2"), item("rain.png", b"3")];
        let more = read(with_items(&pack.element, more).unwrap());
        assert_eq!(codes(&more), ["cat", "mug", "rain"]);
    }

    #[test]
    fn a_packs_id_is_followed_through_its_changes() {
        let mut stickers = StickerSession::default();
        for (from, to) in [("a", "b"), ("b", "c")] {
            stickers.replaced.insert(from.into(), to.into());
        }
        assert_eq!(stickers.current("a"), "c");
        assert_eq!(stickers.current("x"), "x");
    }

    #[test]
    fn a_packs_hash_covers_its_names_and_files_in_any_order() {
        // Worked out by hand from the specification's steps.
        let pack: Element = format!(
            "<pack xmlns='{NS_STICKERS}'><summary>S</summary><name>N</name>\
             <name xml:lang='de'>M</name>\
             <item><file xmlns='{}'><desc>b</desc><hash xmlns='{h}' algo='sha-256'>Yg==</hash>\
             </file></item>\
             <item><file xmlns='{}'><desc>a</desc><hash xmlns='{h}' algo='sha3-256'>Yw==</hash>\
             <hash xmlns='{h}' algo='sha-256'>YQ==</hash></file></item></pack>",
            sharing::NS_METADATA,
            sharing::NS_METADATA,
            h = ns::HASHES,
        )
        .parse()
        .unwrap();
        let by_hand = "name\x1f\x1fN\x1f\x1ename\x1fde\x1fM\x1f\x1esummary\x1f\x1fS\x1f\x1e\x1c\
                       a\x1esha-256\x1fYQ==\x1f\x1esha3-256\x1fYw==\x1f\x1e\x1d\
                       b\x1esha-256\x1fYg==\x1f\x1e\x1d\x1c";
        assert_eq!(
            pack_hash(&pack),
            sharing::hash(by_hand.as_bytes(), &Algo::Sha_256)
        );
    }

    #[test]
    fn a_sticker_shows_without_its_stand_in_text() {
        let (file, sources) = share("wave.png", b"1").described("👋");
        let payloads = |jid: &str| {
            let sticker = format!("<sticker xmlns='{NS_STICKERS}' pack='p1' {jid}/>");
            [sticker.parse().unwrap(), sharing_element(&file, &sources)]
        };
        let own = payloads("");
        let mut shared = sharing::received(&own, "👋").unwrap();
        let pack = received(&own, &mut shared).unwrap();
        assert_eq!((pack.id.as_str(), pack.jid), ("p1", None));
        assert_eq!(shared.caption, "");
        assert!(shared.attachment.sticker);
        assert_eq!(shared.attachment.summary(), "Sticker: 👋");
        let elsewhere = payloads("jid='packs@example.org' node='cats'");
        let pack = received(&elsewhere, &mut shared).unwrap();
        assert_eq!(pack.jid.unwrap().as_str(), "packs@example.org");
        assert_eq!(pack.node.as_deref(), Some("cats"));
        // A file without the mark stays one.
        let mut plain = sharing::received(&own[1..], "👋").unwrap();
        assert!(received(&own[1..], &mut plain).is_none());
        assert_eq!(plain.caption, "👋");
    }
}
