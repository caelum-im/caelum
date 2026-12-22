//! Stickers (XEP-0449): pictures shown on their own, sent from the packs
//! the account publishes, which others may add to theirs.
//!
//! A sticker is a shared file (XEP-0447) marked as one, with a description
//! as the body for clients that do not show it. A pack is a PEP item that
//! describes its files and where they are; its id comes from its content,
//! so a changed pack is a new one. The pictures a user adds go into one
//! pack of their own, uploaded like any other file.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use anemo_core::media::LocalFile;
use anemo_core::{
    Attachment, AttachmentKind, ConversationId, ImagePack, MediaEvent, Message, MessageState,
    PackImage,
};
use anyhow::{Context as _, Result, anyhow, bail};
use base64::Engine as _;
use base64::prelude::BASE64_STANDARD;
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
/// The pack that holds the pictures the user adds.
const OWN_PACK: &str = "My stickers";
/// The largest picture to load or add as a sticker.
const MAX_SIZE: u64 = 4 * 1024 * 1024;

/// A pack a sticker says it is from.
#[derive(Clone, Debug, PartialEq)]
pub struct PackRef {
    pub id: String,
    /// Who publishes it, `None` for the sender.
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

/// Pictures on their way into the user's own pack.
#[derive(Default)]
struct Adding {
    /// Not uploaded yet.
    waiting: usize,
    uploaded: Vec<Share>,
}

#[derive(Default)]
pub struct StickerSession {
    /// The account's packs, once known.
    packs: Option<Vec<Pack>>,
    /// The conversations whose packs the UI asked for.
    listed: HashSet<ConversationId>,
    pub iqs: HashMap<String, StickerIq>,
    /// Pictures to add once the packs are known.
    to_add: Vec<PathBuf>,
    /// Pictures waiting for their upload slot.
    pub slots: HashMap<String, LocalFile>,
    adding: Adding,
}

impl StickerSession {
    /// Forgets what was asked on a stream that is gone: no answer comes.
    pub fn stream_started(&mut self) {
        self.iqs.clear();
        self.adding.waiting -= self.slots.len();
        self.slots.clear();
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
    let hash = pack_hash(&pack)?;
    let id = BASE64_STANDARD.encode(&hash.hash[..18]);
    pack.append_child(hash.into());
    Some((id, pack))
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
                self.stickers_changed();
                let paths = std::mem::take(&mut self.stickers.to_add);
                if !paths.is_empty() {
                    self.add_stickers(paths).await?;
                }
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
                    self.stickers_changed();
                    if let Some(old) = replaces {
                        self.remove_sticker_pack(old).await?;
                    }
                }
                // As for OMEMO: not every server knows the options, and a
                // node may be set up otherwise.
                Err(_) if with_options => self.publish_pack(pack, id, false, replaces).await?,
                Err(e) => bail!("the sticker pack could not be saved: {}", crate::reason(&e)),
            },
            StickerIq::Remove(id) => match result {
                Err(e) if e.defined_condition != DefinedCondition::ItemNotFound => bail!(
                    "the sticker pack could not be removed: {}",
                    crate::reason(&e)
                ),
                _ => {
                    self.stickers
                        .packs
                        .get_or_insert_default()
                        .retain(|pack| pack.id != id);
                    self.stickers_changed();
                }
            },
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
    pub(crate) async fn remove_sticker_pack(&mut self, id: String) -> Result<()> {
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

    /// Adds pictures to the user's own pack: uploads each, then publishes
    /// the pack with them.
    pub(crate) async fn add_stickers(&mut self, paths: Vec<PathBuf>) -> Result<()> {
        if self.stickers.packs.is_none() {
            self.stickers.to_add.extend(paths);
            return self.request_stickers().await;
        }
        let service = self
            .upload
            .clone()
            .ok_or_else(|| anyhow!("your server does not offer file upload (XEP-0363)"))?;
        for path in paths {
            let file = LocalFile::read(&path)?;
            if file.kind != AttachmentKind::Image {
                bail!("{} is not a picture", file.name);
            }
            if file.size > MAX_SIZE.min(service.max_size.unwrap_or(MAX_SIZE)) {
                bail!("{} is too large for a sticker", file.name);
            }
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
            self.stickers.adding.waiting += 1;
        }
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
        anemo_core::rt::spawn(async move {
            let result = async {
                let slot = slot?;
                let headers: Vec<(&'static str, String)> = slot
                    .put
                    .headers
                    .iter()
                    .map(|h| (h.name.as_str(), h.value.clone()))
                    .collect();
                let bytes = anemo_core::fs::read(&file.path)?;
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

    /// A picture for the user's own pack is uploaded, or is not to be.
    pub(crate) async fn on_sticker_uploaded(&mut self, result: Result<Box<Share>>) -> Result<()> {
        let adding = &mut self.stickers.adding;
        adding.waiting = adding.waiting.saturating_sub(1);
        match result {
            Ok(share) => adding.uploaded.push(*share),
            Err(e) => {
                self.ctx.events.error(format!("{e:#}"));
            }
        }
        if adding.waiting > 0 || adding.uploaded.is_empty() {
            return Ok(());
        }
        let uploaded = std::mem::take(&mut adding.uploaded);
        let own = self
            .stickers
            .packs
            .iter()
            .flatten()
            .find(|pack| pack.name == OWN_PACK);
        let mut items: Vec<Element> = own
            .iter()
            .flat_map(|pack| pack.element.children())
            .filter(|c| c.is("item", NS_STICKERS))
            .cloned()
            .collect();
        for share in uploaded {
            let (file, sources) = share.described(&text_for(&share.name));
            let item = Element::builder("item", NS_STICKERS)
                .append(file)
                .append(sources)
                .build();
            // Replaces the same picture added before.
            let hash = |item: &Element| {
                item.get_child("file", sharing::NS_METADATA)
                    .and_then(|f| f.get_child("hash", ns::HASHES))
                    .map(Element::text)
            };
            items.retain(|known| hash(known) != hash(&item));
            items.push(item);
        }
        let replaces = own.map(|pack| pack.id.clone());
        let (id, pack) =
            make_pack(OWN_PACK, items).ok_or_else(|| anyhow!("the pack has no hash"))?;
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
        anemo_core::rt::spawn(async move {
            if let Some(Ok(bytes)) = cached.as_ref().map(anemo_core::fs::read) {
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
                    .map(anemo_core::fs::create_dir_all)
                    .transpose()
                    .and_then(|_| anemo_core::fs::write(path, bytes));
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
    ) -> Result<()> {
        self.require_encryption_state()?;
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
        let (id, element) = make_pack(OWN_PACK, items).unwrap();
        assert_eq!(id.len(), 24);
        let hash = element.get_child("hash", ns::HASHES).unwrap().text();
        assert!(hash.starts_with(&id), "{hash}");
        let pack = Pack::read(&id, &element).unwrap();
        assert!(!pack.restricted());
        let shown = pack.image_pack();
        assert_eq!(shown.name, OWN_PACK);
        let codes: Vec<&str> = shown.images.iter().map(|i| i.shortcode.as_str()).collect();
        assert_eq!(codes, ["cat wave", "cat wave-2"]);
        assert_ne!(shown.images[0].key, shown.images[1].key);
        assert_eq!(pack.stickers[0].attachment.dimensions, Some((64, 48)));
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
