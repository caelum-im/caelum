// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Files shared with what there is to know about them (Stateless File
//! Sharing, XEP-0447), and with their key in encrypted chats (XEP-0448).
//!
//! Vireo sends such an element along with the link that older clients
//! read, both for the same upload. A file with a caption goes as the
//! caption with that element, followed by a message with the link, which
//! says it belongs to the first ("attaching a source", §3.3): so older
//! clients show the text and then the file.

use std::sync::Arc;

use base64::Engine as _;
use base64::prelude::BASE64_STANDARD;
use caelum_core::{Attachment, AttachmentKind};
use caelum_omemo::payload::{FileCipher, FileKey};
use tokio_xmpp::minidom::Element;
use tokio_xmpp::minidom::rxml::xml_ncname;
use tokio_xmpp::parsers::caps::hash_caps;
use tokio_xmpp::parsers::hashes::{Algo, Hash};
use tokio_xmpp::parsers::ns;

use crate::parse::{NS_FALLBACK, cut_fallback};

pub const NS_SHARING: &str = "urn:xmpp:sfs:0";
pub const NS_ENCRYPTED: &str = "urn:xmpp:esfs:0";
pub const NS_METADATA: &str = "urn:xmpp:file:metadata:0";
const NS_URL_DATA: &str = "http://jabber.org/protocol/url-data";
/// Thumbnails (XEP-0264), here held in the message itself.
const NS_THUMBNAIL: &str = "urn:xmpp:thumbs:1";
/// The sizes of the thumbnails to send, in pixels each way, of which the
/// first goes that is no larger than [`THUMBNAIL_BYTES`].
const THUMBNAIL_SIZES: [u32; 3] = [256, 160, 96];
const THUMBNAIL_BYTES: usize = 16 * 1024;
/// The largest thumbnail to read from a message, encoded.
const THUMBNAIL_LIMIT: usize = 256 * 1024;
/// Message Attaching (XEP-0367).
pub const NS_ATTACHING: &str = "urn:xmpp:message-attaching:1";
/// Names the file in its message, which holds one when Vireo sends it.
const FILE_ID: &str = "file";

const CIPHERS: [(&str, FileCipher); 3] = [
    (
        "urn:xmpp:ciphers:aes-128-gcm-nopadding:0",
        FileCipher::Aes128Gcm,
    ),
    (
        "urn:xmpp:ciphers:aes-256-gcm-nopadding:0",
        FileCipher::Aes256Gcm,
    ),
    (
        "urn:xmpp:ciphers:aes-256-cbc-pkcs7:0",
        FileCipher::Aes256Cbc,
    ),
];

/// Where a shared file can be downloaded, and how to tell it is the one
/// that was shared.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Remote {
    /// An `https://`, `http://` or `aesgcm://` address.
    pub url: String,
    /// Decrypts it. (An `aesgcm://` address holds its own.)
    #[serde(default, with = "crate::serial::file_key")]
    pub key: Option<FileKey>,
    /// Of the file itself, decrypted.
    #[serde(default, with = "crate::serial::hash")]
    pub hash: Option<Hash>,
    pub size: Option<u64>,
}

impl Remote {
    /// A file of which only the link is known.
    pub fn link(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            key: None,
            hash: None,
            size: None,
        }
    }
}

/// What a message says of the file it shares, to go by when the file's
/// address comes in a later message.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Described {
    /// Names the file among those of the message.
    id: Option<String>,
    #[serde(with = "crate::serial::hash")]
    hash: Option<Hash>,
    size: Option<u64>,
    /// A small picture of it.
    #[serde(with = "crate::serial::bytes")]
    pub thumbnail: Option<Arc<Vec<u8>>>,
}

impl Described {
    #[cfg(test)]
    pub fn named(id: &str) -> Self {
        Self {
            id: Some(id.to_owned()),
            ..Default::default()
        }
    }

    /// Whether an address for the file `id` is for this one.
    pub fn is(&self, id: Option<&str>) -> bool {
        id.is_none() || self.id.as_deref() == id
    }

    /// The file at an address that came later.
    pub fn at(&self, remote: Remote) -> Remote {
        Remote {
            hash: self.hash.clone(),
            size: self.size,
            ..remote
        }
    }
}

/// A file a message shares.
#[derive(Clone, Debug, PartialEq)]
pub struct Received {
    /// What else the body says: its caption.
    pub caption: String,
    /// Where it is, `None` while the sender has yet to say.
    pub remote: Option<Remote>,
    pub attachment: Attachment,
    pub described: Described,
    /// The files after the first.
    pub more: Vec<Further>,
}

/// A file that a message shares besides its first.
#[derive(Clone, Debug, PartialEq)]
pub struct Further {
    pub remote: Option<Remote>,
    pub attachment: Attachment,
    pub described: Described,
}

/// A picture that goes in a message, for a larger one or a video.
#[derive(Clone, Debug, PartialEq)]
pub struct Thumbnail {
    data: Vec<u8>,
    mime: &'static str,
    width: u32,
    height: u32,
}

/// A thumbnail for a picture, unless that is small itself or not one Vireo
/// can read. It decodes the picture, so it belongs on a background thread.
pub fn thumbnail(picture: &[u8]) -> Option<Thumbnail> {
    THUMBNAIL_SIZES
        .iter()
        .map_while(|size| caelum_image::thumbnail(picture, *size).ok().flatten())
        .find(|made| made.data.len() <= THUMBNAIL_BYTES)
        .map(|made| Thumbnail {
            data: made.data,
            mime: made.mime,
            width: made.width,
            height: made.height,
        })
}

/// The first thumbnail a file's metadata holds. Those kept elsewhere are
/// left there: loading one would tell its host who reads the message.
fn held_thumbnail(file: &Element) -> Option<Arc<Vec<u8>>> {
    file.children()
        .filter(|c| c.is("thumbnail", NS_THUMBNAIL))
        .find_map(|thumbnail| {
            let (kind, data) = thumbnail
                .attr("uri")?
                .strip_prefix("data:image/")?
                .split_once(',')?;
            // Not a picture, but a hash to paint a blurred one from.
            if data.len() > THUMBNAIL_LIMIT || kind.starts_with("thumbhash") {
                return None;
            }
            let data = data.split_whitespace().collect::<String>();
            kind.ends_with(";base64")
                .then(|| BASE64_STANDARD.decode(data).ok())?
                .map(Arc::new)
        })
}

/// The hash of a file, `None` for algorithms Vireo does not know or trust.
pub fn hash(data: &[u8], algo: &Algo) -> Option<Hash> {
    if *algo == Algo::Sha_1 {
        return None;
    }
    // Hashes any data, whatever its name.
    hash_caps(data, algo.clone()).ok()
}

/// A file of the user's, uploaded.
#[derive(Debug)]
pub struct Share {
    pub name: String,
    pub mime: String,
    pub size: u64,
    pub hash: Option<Hash>,
    pub dimensions: Option<(u32, u32)>,
    pub duration_ms: Option<u64>,
    pub url: String,
    pub key: Option<FileKey>,
    pub thumbnail: Option<Thumbnail>,
}

fn text(name: &str, ns: &str, text: impl ToString) -> Element {
    Element::builder(name, ns).append(text.to_string()).build()
}

impl Share {
    /// The elements that share it: the file, and that the message's body is
    /// only for clients that do not know them.
    pub fn elements(&self) -> [Element; 2] {
        [self.sharing(None), fallback()]
    }

    /// The element that shares it in a message whose body is its caption.
    pub fn captioned(&self) -> Element {
        self.sharing(Some(FILE_ID))
    }

    /// The elements of the message with the link of a file that the message
    /// `target` shared with a caption.
    pub fn link(&self, target: &str) -> [Element; 3] {
        let sources = Element::builder("sources", NS_SHARING)
            .attr(xml_ncname!("id").into(), FILE_ID)
            .append(self.source())
            .build();
        let attach = Element::builder("attach-to", NS_ATTACHING)
            .attr(xml_ncname!("id").into(), target)
            .build();
        [attach, sources, fallback()]
    }

    fn sharing(&self, id: Option<&str>) -> Element {
        let disposition = match AttachmentKind::from_mime(&self.mime) {
            AttachmentKind::File => "attachment",
            _ => "inline",
        };
        Element::builder("file-sharing", NS_SHARING)
            .attr(xml_ncname!("disposition").into(), disposition)
            .attr(xml_ncname!("id").into(), id)
            .append(self.file(None))
            .append(self.sources())
            .build()
    }

    /// The file and its sources as a sticker pack lists them, with what the
    /// picture shows.
    pub fn described(&self, desc: &str) -> (Element, Element) {
        (self.file(Some(desc)), self.sources())
    }

    fn file(&self, desc: Option<&str>) -> Element {
        let meta = |name: &str, value: &dyn ToString| text(name, NS_METADATA, value.to_string());
        let mut file = Element::builder("file", NS_METADATA)
            .append(meta("media-type", &self.mime))
            .append(meta("name", &self.name))
            .append(meta("size", &self.size))
            .append_all(desc.map(|desc| meta("desc", &desc)));
        if let Some(hash) = &self.hash {
            file = file.append(Element::from(hash.clone()));
        }
        if let Some((width, height)) = self.dimensions {
            file = file
                .append(meta("width", &width))
                .append(meta("height", &height));
        }
        if let Some(length) = self.duration_ms {
            file = file.append(meta("length", &length));
        }
        if let Some(made) = &self.thumbnail {
            let data = BASE64_STANDARD.encode(&made.data);
            file = file.append(
                Element::builder("thumbnail", NS_THUMBNAIL)
                    .attr(
                        xml_ncname!("uri").into(),
                        format!("data:{};base64,{data}", made.mime),
                    )
                    .attr(xml_ncname!("media-type").into(), made.mime)
                    .attr(xml_ncname!("width").into(), made.width.to_string())
                    .attr(xml_ncname!("height").into(), made.height.to_string())
                    .build(),
            );
        }
        file.build()
    }

    fn sources(&self) -> Element {
        Element::builder("sources", NS_SHARING)
            .append(self.source())
            .build()
    }

    /// Where it can be downloaded, and its key if it has one.
    fn source(&self) -> Element {
        let url = Element::builder("url-data", NS_URL_DATA)
            .attr(xml_ncname!("target").into(), self.url.as_str())
            .build();
        match &self.key {
            None => url,
            Some(key) => Element::builder("encrypted", NS_ENCRYPTED)
                .attr(xml_ncname!("cipher").into(), cipher_name(key.cipher))
                .append(text("key", NS_ENCRYPTED, BASE64_STANDARD.encode(&*key.key)))
                .append(text("iv", NS_ENCRYPTED, BASE64_STANDARD.encode(&key.iv)))
                .append(Element::builder("sources", NS_SHARING).append(url).build())
                .build(),
        }
    }
}

/// Says that a message's body only stands in for its file.
fn fallback() -> Element {
    Element::builder("fallback", NS_FALLBACK)
        .attr(xml_ncname!("for").into(), NS_SHARING)
        .append(Element::builder("body", NS_FALLBACK).build())
        .build()
}

fn cipher_name(cipher: FileCipher) -> &'static str {
    CIPHERS
        .iter()
        .find(|(_, c)| *c == cipher)
        .map_or("", |(name, _)| name)
}

/// Whether an element shares a file, says where one is, or that the body
/// stands in for one. In an encrypted message these hold the file's key.
/// Also whether it says that the file is a sticker.
pub fn is_sharing(element: &Element) -> bool {
    element.is("file-sharing", NS_SHARING)
        || element.is("sources", NS_SHARING)
        || element.is("sticker", crate::stickers::NS_STICKERS)
        || is_fallback(element)
}

fn is_fallback(element: &Element) -> bool {
    element.is("fallback", NS_FALLBACK) && element.attr("for") == Some(NS_SHARING)
}

/// Whether a message shares a file with a description, so that it needs no
/// body.
pub fn shares(payloads: &[Element]) -> bool {
    payloads.iter().any(|p| p.is("file-sharing", NS_SHARING))
}

/// Where a file is that an earlier message shared: the id of that message,
/// and of the file in it, if it has one.
pub fn attached(payloads: &[Element]) -> Option<(String, Option<String>, Remote)> {
    let target = payloads
        .iter()
        .find(|p| p.is("attach-to", NS_ATTACHING))?
        .attr("id")?;
    let sources = payloads.iter().find(|p| p.is("sources", NS_SHARING))?;
    let (url, key) = sources
        .children()
        .find_map(|source| usable(source, false))?;
    let remote = Remote {
        key,
        ..Remote::link(url)
    };
    Some((
        target.to_owned(),
        sources.attr("id").map(str::to_owned),
        remote,
    ))
}

/// The files a message shares.
pub fn received(payloads: &[Element], body: &str) -> Option<Received> {
    let mut files = payloads
        .iter()
        .filter(|p| p.is("file-sharing", NS_SHARING))
        .filter_map(shared);
    let first = files.next()?;
    let more: Vec<Further> = files.collect();
    let urls: Vec<&str> = std::iter::once(&first)
        .chain(&more)
        .filter_map(|file| Some(file.remote.as_ref()?.url.as_str()))
        .collect();
    Some(Received {
        caption: besides(payloads, body, &urls),
        remote: first.remote,
        attachment: first.attachment,
        described: first.described,
        more,
    })
}

/// The file an element shares, unless Vireo can use no source it gives.
fn shared(sharing: &Element) -> Option<Further> {
    let file = sharing.get_child("file", NS_METADATA)?;
    let meta = |name: &str| {
        file.get_child(name, NS_METADATA)
            .map(|e| e.text().trim().to_owned())
            .filter(|text| !text.is_empty())
    };
    let size = meta("size").and_then(|s| s.parse().ok());
    // The first hash Vireo can check.
    let hash = file
        .children()
        .filter_map(|c| Hash::try_from(c.clone()).ok())
        .find(|h| self::hash(&[], &h.algo).is_some());
    let remote = match sharing.get_child("sources", NS_SHARING) {
        Some(sources) => {
            let (url, key) = sources
                .children()
                .find_map(|source| usable(source, hash.is_some()))?;
            Some(Remote {
                url,
                key,
                hash: hash.clone(),
                size,
            })
        }
        None => None,
    };
    let url = remote.as_ref().map_or("", |r| &r.url);

    let name = meta("name")
        .map(|name| safe_name(&name))
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| crate::parse::name_in_url(url));
    let mime = meta("media-type").or_else(|| caelum_core::media::guess_mime(&name));
    let thumbnail = held_thumbnail(file);
    let number = |name: &str| meta(name).and_then(|n| n.parse::<u32>().ok());
    let attachment = Attachment {
        kind: mime
            .as_deref()
            .map_or(AttachmentKind::File, AttachmentKind::from_mime),
        name,
        mime,
        size,
        dimensions: number("width")
            .zip(number("height"))
            // As older versions of XEP-0446 had it.
            .or_else(|| {
                let (w, h) = meta("dimensions")?
                    .split_once('x')
                    .map(|(w, h)| (w.parse(), h.parse()))?;
                Some((w.ok()?, h.ok()?))
            })
            .filter(|(w, h)| *w > 0 && *h > 0),
        duration_ms: meta("length").and_then(|l| l.parse().ok()),
        has_thumbnail: thumbnail.is_some(),
        ..Default::default()
    };
    Some(Further {
        remote,
        attachment,
        described: Described {
            id: sharing.attr("id").map(str::to_owned),
            hash,
            size,
            thumbnail,
        },
    })
}

/// The address and key a source gives, if Vireo can use it and tell that
/// what it gets there is the file: from its hash, or else from where or how
/// it is kept.
fn usable(source: &Element, hashed: bool) -> Option<(String, Option<FileKey>)> {
    let address = |source: &Element, secure: bool| {
        let url = source
            .is("url-data", NS_URL_DATA)
            .then(|| source.attr("target"))??
            .trim();
        (url.starts_with("https://") || !secure && url.starts_with("http://"))
            .then(|| url.to_owned())
    };
    if !source.is("encrypted", NS_ENCRYPTED) {
        return Some((address(source, !hashed)?, None));
    }
    let (_, cipher) = *CIPHERS
        .iter()
        .find(|(name, _)| source.attr("cipher") == Some(*name))?;
    if cipher == FileCipher::Aes256Cbc && !hashed {
        return None;
    }
    let bytes = |name: &str| {
        let text = source.get_child(name, NS_ENCRYPTED)?.text();
        BASE64_STANDARD
            .decode(text.split_whitespace().collect::<String>())
            .ok()
    };
    let key = FileKey::new(cipher, bytes("key")?, bytes("iv")?);
    let url = source
        .get_child("sources", NS_SHARING)?
        .children()
        .find_map(|source| address(source, false))?;
    Some((url, Some(key)))
}

/// The body without what stands in for the files at `urls`.
fn besides(payloads: &[Element], body: &str, urls: &[&str]) -> String {
    let ranges: Vec<(usize, usize)> = payloads
        .iter()
        .filter(|p| is_fallback(p))
        .flat_map(|p| p.children().filter(|c| c.name() == "body"))
        .map(|range| {
            let at = |name: &str| range.attr(name).and_then(|n| n.parse().ok());
            (at("start").unwrap_or(0), at("end").unwrap_or(usize::MAX))
        })
        .collect();
    let rest = cut_fallback(body, &ranges).0;
    let lone = rest.trim();
    let link = lone.is_empty()
        || lone.split_whitespace().all(|word| urls.contains(&word))
        || lone.starts_with("aesgcm://") && !lone.contains(char::is_whitespace)
        || payloads
            .iter()
            .filter(|p| p.is("x", ns::OOB))
            .filter_map(|p| p.get_child("url", ns::OOB))
            .any(|oob| oob.text().trim() == lone);
    if link { String::new() } else { rest }
}

/// A file name that names no other folder.
fn safe_name(name: &str) -> String {
    let name: String = name
        .chars()
        .map(|c| match c {
            '/' | '\\' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    match name.trim() {
        "." | ".." => String::new(),
        name => name.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn share(key: Option<FileKey>) -> Share {
        Share {
            name: "summit.jpg".into(),
            mime: "image/jpeg".into(),
            size: 7,
            hash: hash(b"picture", &Algo::Sha_256),
            dimensions: Some((4, 3)),
            duration_ms: None,
            url: "https://up.example.org/a/x.jpg".into(),
            key,
            thumbnail: Some(Thumbnail {
                data: b"small".to_vec(),
                mime: "image/jpeg",
                width: 2,
                height: 1,
            }),
        }
    }

    #[test]
    fn a_shared_file_comes_with_what_is_known_about_it() {
        let share = share(None);
        let received = received(&share.elements(), &share.url).unwrap();
        assert_eq!(received.caption, "");
        let (remote, attachment) = (received.remote.unwrap(), received.attachment);
        assert_eq!(remote.url, share.url);
        assert_eq!((remote.hash, remote.size), (share.hash, Some(7)));
        assert_eq!(attachment.name, "summit.jpg");
        assert_eq!(attachment.kind, AttachmentKind::Image);
        assert_eq!(attachment.dimensions, Some((4, 3)));
        assert!(attachment.has_thumbnail);
        assert_eq!(**received.described.thumbnail.unwrap(), *b"small");
    }

    #[test]
    fn only_thumbnails_in_the_message_are_read() {
        let held = |uri: &str| {
            let file = format!(
                "<file xmlns='{NS_METADATA}'>\
                 <thumbnail xmlns='{NS_THUMBNAIL}' uri='https://example.org/t.png'/>\
                 <thumbnail xmlns='{NS_THUMBNAIL}' uri='{uri}'/></file>"
            );
            held_thumbnail(&file.parse().unwrap()).map(|data| data.to_vec())
        };
        assert_eq!(held("data:image/png;base64,aGk="), Some(b"hi".to_vec()));
        assert_eq!(held("data:image/thumbhash;base64,aGk="), None);
        assert_eq!(held("data:text/plain;base64,aGk="), None);
        assert_eq!(held("cid:sha1+00@bob.xmpp.org"), None);
    }

    #[test]
    fn a_message_may_share_several_files() {
        let file = |id: &str, target: &str| -> Element {
            format!(
                "<file-sharing xmlns='{NS_SHARING}' id='{id}'><file xmlns='{NS_METADATA}'>\
                 <name>{id}.jpg</name></file><sources>\
                 <url-data xmlns='{NS_URL_DATA}' target='{target}'/></sources></file-sharing>"
            )
            .parse()
            .unwrap()
        };
        let payloads = [
            file("lost", "ftp://example.org/lost"),
            file("a", "https://example.org/a"),
            file("b", "https://example.org/b"),
        ];
        let shared = received(&payloads, "Two views").unwrap();
        assert_eq!(shared.caption, "Two views");
        assert_eq!(shared.attachment.name, "a.jpg");
        let [second] = &shared.more[..] else {
            panic!("{:?}", shared.more);
        };
        assert_eq!(second.attachment.name, "b.jpg");
        assert!(second.described.is(Some("b")));
        assert_eq!(second.remote.as_ref().unwrap().url, "https://example.org/b");
        let links = "https://example.org/a\nhttps://example.org/b";
        assert_eq!(received(&payloads, links).unwrap().caption, "");
    }

    #[test]
    fn an_encrypted_file_comes_with_its_key() {
        let (_, key) = caelum_omemo::payload::seal_file(b"picture");
        let elements = share(Some(key.clone())).elements();
        assert!(elements.iter().all(is_sharing));
        let link = format!("aesgcm://up.example.org/a/x.jpg#{}", key.fragment());
        // The body is for older clients, also where nothing says so.
        for payloads in [&elements[..], &elements[..1]] {
            let received = received(payloads, &link).unwrap();
            assert_eq!(received.caption, "");
            assert_eq!(received.remote.unwrap().key.as_ref(), Some(&key));
        }
    }

    #[test]
    fn a_captioned_files_link_names_the_file() {
        let (_, key) = caelum_omemo::payload::seal_file(b"picture");
        let share = share(Some(key.clone()));
        let file = received(&[share.captioned()], "Look").unwrap();
        assert_eq!(file.caption, "Look");
        assert!(file.remote.is_some());

        let link = share.link("m1");
        // Nothing with the key stays outside the encryption.
        let outside: Vec<&Element> = link.iter().filter(|e| !is_sharing(e)).collect();
        assert_eq!(outside.len(), 1);
        assert_eq!(outside[0].children().count(), 0);
        let (target, id, remote) = attached(&link).unwrap();
        assert_eq!(target, "m1");
        assert!(file.described.is(id.as_deref()));
        assert!(!file.described.is(Some("another")));
        assert_eq!(file.described.at(remote), file.remote.unwrap());
        assert!(attached(&share.elements()).is_none());
    }

    #[test]
    fn a_file_may_be_announced_before_its_address() {
        let announced: Element = format!(
            "<file-sharing xmlns='{NS_SHARING}' id='a'><file xmlns='{NS_METADATA}'>\
             <name>x.ogg</name></file></file-sharing>"
        )
        .parse()
        .unwrap();
        let file = received(&[announced], "").unwrap();
        assert_eq!(file.remote, None);
        assert_eq!(file.attachment.name, "x.ogg");
    }

    /// A share with these sources, and with the hash of its file or not.
    fn from(sources: &str, hashed: bool, body: &str) -> Option<Received> {
        let hash = match hashed {
            true => String::from(&Element::from(hash(b"x", &Algo::Sha_256).unwrap())),
            false => "<hash xmlns='urn:xmpp:hashes:2' algo='sha-1'>AAAA</hash>".to_owned(),
        };
        let sharing = format!(
            "<file-sharing xmlns='{NS_SHARING}'><file xmlns='{NS_METADATA}'>\
             <name>../../etc/x.ogg</name><length>1500</length>{hash}</file>\
             <sources>{sources}</sources></file-sharing>"
        );
        received(&[sharing.parse().unwrap()], body)
    }

    #[test]
    fn only_sources_that_can_be_trusted_are_used() {
        let url = |url: &str| format!("<url-data xmlns='{NS_URL_DATA}' target='{url}'/>");
        let http = url("http://example.org/x");
        assert!(from(&http, false, "").is_none());
        assert!(from(&http, true, "").is_some());
        let both = format!("{}{http}{}", url("ftp://x"), url("https://example.org/y"));
        let received = from(&both, false, "").unwrap();
        assert_eq!(received.remote.unwrap().url, "https://example.org/y");
        let attachment = received.attachment;
        assert_eq!(attachment.name, ".._.._etc_x.ogg");
        assert_eq!(attachment.kind, AttachmentKind::Audio);
        assert_eq!(attachment.duration_ms, Some(1500));

        let encrypted = |cipher: &str| {
            format!(
                "<encrypted xmlns='{NS_ENCRYPTED}' cipher='{cipher}'><key>AAAA</key>\
                 <iv>AAAA</iv><sources xmlns='{NS_SHARING}'>{http}</sources></encrypted>"
            )
        };
        let [_, (gcm, _), (cbc, _)] = CIPHERS;
        assert!(from(&encrypted(gcm), false, "").is_some());
        assert!(from(&encrypted(cbc), false, "").is_none(), "unchecked");
        assert!(from(&encrypted(cbc), true, "").is_some());
        assert!(from(&encrypted("rot13"), true, "").is_none());
    }

    #[test]
    fn other_text_stays_with_the_file() {
        let source = format!("<url-data xmlns='{NS_URL_DATA}' target='https://example.org/x'/>");
        let rest = |body: &str| from(&source, false, body).unwrap().caption;
        assert_eq!(rest("Look at this"), "Look at this");
        assert_eq!(rest("https://example.org/x"), "");
    }
}
